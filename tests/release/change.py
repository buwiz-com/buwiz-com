#!/usr/bin/env python3
"""The change from the release before to this one, and back, with both programs.

change.py OLD NEW: two folders, each with a built buwiz-cloud and buwiz-sender. It
works on the empty database of DATABASE_URL (psql must be there), on this machine
only, with made-up people. No switch is set. In order:

1. the release before, with people signed in and rows of every kind (rows.sql);
2. this release on the same database: the same sessions and tokens go on, no row is
   lost, a new person can sign up;
3. the release before does not start on the newer database;
4. the down files in reverse, the release before again: the same again;
5. this release once more while somebody holds a lock: it gives up, is started
   again as systemd does, and comes up once the lock is gone.
"""

import base64
import collections
import http.client
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import urllib.parse

HERE = pathlib.Path(__file__).resolve().parent
MIGRATIONS = HERE.parent.parent / "migrations"
PORT, SENDER_PORT = 18080, 13009
ORIGIN = f"http://localhost:{PORT}"
BEFORE = 33
NEWEST = max(int(path.name[:4]) for path in MIGRATIONS.glob("*.sql"))
# Whose rows must be the same after each change. Sign-ins and tokens change with use.
KEPT = (
    "accounts tin_claims claim_grants claim_access_requests claim_invites claim_audit grant_audit account_audit "
    "claim_details claim_documents tickets submissions tin_confirmations tin_confirmation_signatures tin_mail_reads "
    "tin_copy_settings tin_copy_audit devices oauth_clients pin_resets claim_handoffs"
).split()

work = pathlib.Path(tempfile.mkdtemp())
running = {}


def say(text):
    print(f"\n=== {text}", flush=True)


def sql(text):
    done = subprocess.run(
        ["psql", "-XqtA", "-v", "ON_ERROR_STOP=1", os.environ["DATABASE_URL"], "-c", text],
        capture_output=True, text=True,
    )
    assert done.returncode == 0, done.stderr
    return done.stdout.strip()


def sql_file(path, *extra):
    done = subprocess.run(
        ["psql", "-Xq", "-1", "-v", "ON_ERROR_STOP=1", os.environ["DATABASE_URL"], *extra, "-f", str(path)],
        capture_output=True, text=True,
    )
    assert done.returncode == 0, f"{path.name}: {done.stderr}"


def version():
    return int(sql("SELECT max(version) FROM _sqlx_migrations WHERE success"))


def random_key():
    return base64.b64encode(os.urandom(32)).decode()


def settings():
    """What both programs get: keys made for this run, and no switch."""
    seed = os.urandom(32)
    der = bytes.fromhex("302e020100300506032b657004220420") + seed
    public = subprocess.run(
        ["openssl", "pkey", "-inform", "DER", "-pubout", "-outform", "DER"], input=der, capture_output=True, check=True
    ).stdout[-32:]
    secret = random_key()
    base = {"PATH": os.environ["PATH"], "HOME": str(work), "RUST_LOG": "info"}
    cloud = base | {
        "DATABASE_URL": os.environ["DATABASE_URL"],
        "DOCUMENT_KEY": random_key(),
        "HOST": "127.0.0.1",
        "PORT": str(PORT),
        "ACCOUNT_ORIGIN": ORIGIN,
        "MAIL_TRANSPORT": "log",
        "ADMIN_EMAILS": "admin@example.test",
        "TICKET_SIGNING_KEY": base64.b64encode(seed).decode(),
        "SENDER_SECRET": secret,
        "SENDER_URL": f"http://127.0.0.1:{SENDER_PORT}",
        "DOWNLOADS_URL": "http://127.0.0.1:9",
        "GITHUB_API_URL": "http://127.0.0.1:9",
    }
    sender = base | {
        "SENDER_PORT": str(SENDER_PORT),
        "ACCOUNT_ORIGIN": ORIGIN,
        "TICKET_PUBLIC_KEYS": base64.urlsafe_b64encode(public).decode().rstrip("="),
        "SENDER_SECRET": secret,
        "SENDER_HPKE_KEY": random_key(),
        "RECEIPT_SIGNING_KEY": random_key(),
        "BIR_RELAY_MODE": "dry_run",
    }
    return {"buwiz-cloud": cloud, "buwiz-sender": sender}


SETTINGS = settings()


def start(folder, name):
    log = open(work / f"{name}.log", "ab")
    running[name] = subprocess.Popen(
        [str(folder / name)], env=SETTINGS[name], cwd=work, stdout=log, stderr=log
    )


def stop():
    for name, program in list(running.items()):
        if program.poll() is None:
            program.terminate()
            program.wait(30)
        del running[name]


def healthy():
    try:
        return ask("GET", "/healthz")[0] == 200
    except OSError:
        return False


def put(folder, wait=90):
    """Both programs of a release in place of the ones that run; like systemd, a server
    that ends is started again after 2 seconds. Answers the seconds away and how many
    starts gave up."""
    began, gave_up = time.monotonic(), 0
    stop()
    start(folder, "buwiz-sender")
    start(folder, "buwiz-cloud")
    while not healthy():
        assert time.monotonic() - began < wait, "the server did not come up"
        if running["buwiz-cloud"].poll() is not None:
            gave_up += 1
            time.sleep(2)
            start(folder, "buwiz-cloud")
        time.sleep(0.2)
    assert running["buwiz-sender"].poll() is None, "the sender ended"
    return time.monotonic() - began, gave_up


def ask(method, path, body=None, headers=None):
    connection = http.client.HTTPConnection("127.0.0.1", PORT, timeout=20)
    connection.request(method, path, body, {"Host": f"account.localhost:{PORT}"} | (headers or {}))
    response = connection.getresponse()
    answer = response.status, response.headers, response.read().decode("utf-8", "replace")
    connection.close()
    return answer


def ask_json(method, path, body=None, headers=None):
    status, _, text = ask(method, path, body, headers)
    assert status == 200, f"{method} {path}: {status} {text[:300]}"
    return json.loads(text)


class Person:
    """One browser: its cookies."""

    def __init__(self, email):
        self.email, self.cookies = email, {}

    def send(self, method, path, body=None, kind="application/x-www-form-urlencoded"):
        headers = {"Origin": ORIGIN, "Cookie": "; ".join(f"{k}={v}" for k, v in self.cookies.items())}
        if body is not None:
            headers["Content-Type"] = kind
        status, answered, text = ask(method, path, body, headers)
        for cookie in answered.get_all("Set-Cookie") or []:
            name, _, value = cookie.split(";")[0].partition("=")
            self.cookies[name] = value
        return status, answered.get("Location", ""), text

    def form(self, path, **fields):
        return self.send("POST", path, urllib.parse.urlencode(fields))

    def sign_in(self):
        self.form("/auth/email/start", email=self.email, next="/account")
        time.sleep(1)
        lines = [line for line in (work / "buwiz-cloud.log").read_text().splitlines() if self.email in line]
        codes = re.findall(r'code\S*?="?(\d{6})', re.sub(r"\x1b\[\d*m", "", "\n".join(lines)))
        assert codes, f"no code in the log for {self.email}"
        status, to, _ = self.form("/auth/email/verify", email=self.email, code=codes[-1], next="/account")
        assert (status, to) == (303, "/account"), f"sign-in: {status} {to}"

    def add_tin(self, tin, name):
        """Adds a business TIN with its papers and answers the claim's id."""
        edge = "made-up-edge"
        parts = [("kind", None, b"business"), ("tin", None, tin.encode()), ("registered_name", None, name.encode())]
        parts += [("form_2303", "f.pdf", b"%PDF-1.7\nscan\n"), ("government_id", "id.png", b"\x89PNG\r\n\x1a\nid")]
        body = b""
        for field, filename, data in parts:
            extra = f'; filename="{filename}"' if filename else ""
            body += f'--{edge}\r\nContent-Disposition: form-data; name="{field}"{extra}\r\n\r\n'.encode() + data + b"\r\n"
        body += f"--{edge}--\r\n".encode()
        status, to, _ = self.send("POST", "/tins/claims", body, f"multipart/form-data; boundary={edge}")
        root = tin.replace("-", "")
        claim = sql(f"SELECT id FROM tin_claims WHERE tin_root = '{root}' AND status = 'pending'")
        assert claim, f"no claim: {status} {to}"
        return claim

    def approve(self, claim):
        status, to, _ = self.form(f"/staff/claims/{claim}/decision", decision="approve")
        assert sql(f"SELECT status FROM tin_claims WHERE id = '{claim}'") == "approved", f"{status} {to}"


class App:
    """The app on a device: its tokens."""

    def __init__(self, person):
        json_kind = {"Content-Type": "application/json"}
        asked = ask_json("POST", "/auth/device/start", json.dumps({"client_id": "buwiz-desktop"}), json_kind)
        person.form("/device/decision", user_code=asked["user_code"], decision="approve")
        time.sleep(asked.get("interval", 5) + 1)
        body = json.dumps({"client_id": "buwiz-desktop", "device_code": asked["device_code"]})
        self.take(ask_json("POST", "/auth/device/poll", body, json_kind))

    def take(self, tokens):
        self.access, self.refresh = tokens["access_token"], tokens["refresh_token"]

    def tins(self):
        headers = {"Authorization": f"Bearer {self.access}"}
        return ask_json("GET", "/api/tax-profiles?include=all,details", None, headers)["profiles"]

    def renew(self):
        fields = {"grant_type": "refresh_token", "refresh_token": self.refresh, "client_id": "buwiz-desktop"}
        headers = {"Content-Type": "application/x-www-form-urlencoded"}
        self.take(ask_json("POST", "/oauth/token", urllib.parse.urlencode(fields), headers))


def columns():
    text = sql(
        "SELECT json_object_agg(table_name, names) FROM (SELECT table_name, json_agg(column_name) names "
        "FROM information_schema.columns WHERE table_schema = 'public' GROUP BY 1) t"
    )
    return json.loads(text)


def rows(known):
    """The rows of KEPT, with the columns that the release before has."""
    kept = {}
    for table in KEPT:
        listed = json.loads(sql(f"SELECT coalesce(json_agg(to_jsonb(t)), '[]') FROM {table} t"))
        kept[table] = collections.Counter(json.dumps([row[name] for name in known[table]]) for row in listed)
    return kept


def same_rows(first, now):
    for table, listed in first.items():
        lost = listed - now[table]
        assert not lost, f"{table}: {sum(lost.values())} rows changed or lost, such as {next(iter(lost))}"
    print(f"every one of {sum(sum(listed.values()) for listed in first.values())} rows as before")


def schema():
    return sql(
        "SELECT string_agg(line, chr(10) ORDER BY line) FROM ("
        "SELECT concat_ws(' ', table_name, column_name, data_type, is_nullable, column_default) line"
        " FROM information_schema.columns WHERE table_schema = 'public'"
        " UNION ALL SELECT conrelid::regclass || ' ' || conname || ' ' || pg_get_constraintdef(oid)"
        " FROM pg_constraint WHERE connamespace = 'public'::regnamespace"
        " UNION ALL SELECT indexdef FROM pg_indexes WHERE schemaname = 'public'"
        " UNION ALL SELECT pg_get_triggerdef(oid) FROM pg_trigger WHERE NOT tgisinternal) t"
    )


def goes_on(owner, staff, app, first):
    """The sessions and tokens from before still work, unrenewed and renewed."""
    for person, path in ((owner, "/tins"), (staff, "/staff")):
        status, to, _ = person.send("GET", path)
        assert status == 200, f"{path}: {status} {to}"
    listed = app.tins()
    assert len(listed) == len(first), listed
    for was, now in zip(first, listed):
        changed = {name: (value, now.get(name)) for name, value in was.items() if now.get(name) != value}
        assert not changed, f"the app's list changed: {changed}"
    app.renew()
    assert app.tins() == listed
    print("the same sessions and tokens go on, and the tokens renew")


def main(old, new):
    # It changes the database it is given and takes it back and forth.
    host = urllib.parse.urlparse(os.environ["DATABASE_URL"]).hostname
    assert host in ("localhost", "127.0.0.1"), "only a database on this machine"
    tables = sql("SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public'")
    assert tables == "0", "only an empty database"

    say(f"1. the release before, on an empty database, up to {BEFORE}")
    put(old)
    assert version() == BEFORE, version()
    sql_file(HERE / "rows.sql")
    sql("UPDATE submissions SET status = 'sent' WHERE status = 'sending'")
    owner, staff = Person("owner@example.test"), Person("admin@example.test")
    owner.sign_in()
    staff.sign_in()
    staff.approve(owner.add_tin("345-678-912", "Made Up Trading"))
    app = App(owner)
    first = app.tins()
    assert len(first) == 1 and first[0]["status"] == "approved", first
    put(old)
    time.sleep(5)
    known, plan = columns(), schema()
    kept = rows(known)
    goes_on(owner, staff, app, first)

    say(f"2. this release, from {BEFORE} to {NEWEST}, every switch off")
    away, gave_up = put(new)
    assert (version(), gave_up) == (NEWEST, 0)
    print(f"away for {away:.1f} seconds")
    time.sleep(5)
    same_rows(kept, rows(known))
    goes_on(owner, staff, app, first)
    newcomer = Person("new@example.test")
    newcomer.sign_in()
    claim = newcomer.add_tin("345-678-913", "Made Up Store")
    staff.approve(claim)
    print("a new person signs up and has a TIN approved")

    if NEWEST == BEFORE:
        put(old)
        time.sleep(5)
        same_rows(kept, rows(known))
        goes_on(owner, staff, app, first)
        say("ALL RIGHT, and no migration between the two")
        return

    say("3. the release before does not start on the newer database")
    stop()
    start(old, "buwiz-cloud")
    assert running["buwiz-cloud"].wait(30) != 0
    assert version() == NEWEST
    print("it ends at once and changes nothing")

    say(f"4. back from {NEWEST} to {BEFORE}, and the release before")
    put(new)
    time.sleep(5)
    stop()
    for number in range(NEWEST, BEFORE, -1):
        [down] = MIGRATIONS.glob(f"{number:04d}_*.down.sql")
        sql_file(down)
    assert (version(), schema()) == (BEFORE, plan), "the schema is not the one from before"
    put(old)
    time.sleep(5)
    same_rows(kept, rows(known))
    goes_on(owner, staff, app, first)
    assert newcomer.send("GET", "/tins")[0] == 200
    assert sql(f"SELECT status FROM tin_claims WHERE id = '{claim}'") == "approved"
    print("who came in between is there too")

    pending = [path for path in MIGRATIONS.glob("*.up.sql") if int(path.name[:4]) > BEFORE]
    if not any("ALTER TABLE tin_claims" in path.read_text() for path in pending):
        say("ALL RIGHT, and no migration waits for the lock of the last step")
        return

    say("5. this release again, while somebody holds a lock for 25 seconds")
    holder = subprocess.Popen(
        ["psql", "-Xq", os.environ["DATABASE_URL"], "-c",
         "BEGIN; LOCK TABLE tin_claims IN ACCESS SHARE MODE; SELECT pg_sleep(25); COMMIT"],
        stdout=subprocess.DEVNULL,
    )
    time.sleep(1)
    away, gave_up = put(new)
    assert holder.wait(5) == 0
    assert gave_up > 0 and version() == NEWEST, (gave_up, version())
    print(f"{gave_up} starts gave up on the lock; away for {away:.1f} seconds")
    time.sleep(5)
    same_rows(kept, rows(known))
    goes_on(owner, staff, app, first)
    say("ALL RIGHT")


if __name__ == "__main__":
    try:
        main(*(pathlib.Path(folder).resolve() for folder in sys.argv[1:]))
    except BaseException:
        for log in sorted(work.glob("*.log")):
            lines = re.sub(r"\x1b\[\d*m", "", log.read_text()).splitlines()
            print(f"--- {log.name}, its end", *lines[-40:], sep="\n", flush=True)
        raise
    finally:
        stop()
