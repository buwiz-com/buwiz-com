// Hands letters to the built program as Cloudflare does, in Cloudflare's own simulator. The tests in
// Rust cannot see what only the real surroundings show: the events, the store, the clock, the answers
// and a call that stops the program there. Every letter is made up, and nothing leaves this machine:
// all requests to the outside end in `outside`.
//
// Run it after `worker-build --release`: node tests/worker/letter.mjs [folder of the build]
import assert from 'node:assert/strict';
import { createHash, createHmac, generateKeyPairSync, randomBytes, sign } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Log, LogLevel, Miniflare, Response, convertV4MiniflareOptions } from 'miniflare';

const folder = path.resolve(import.meta.dirname, '../..');
const build = path.resolve(process.argv[2] ?? path.join(folder, 'build'));
const settings = readFileSync(path.join(folder, 'wrangler.toml'), 'utf8');
const state = mkdtempSync(path.join(tmpdir(), 'buwiz-bir-mail-'));

const DOMAIN = 'buwiz.example', TIN = '123456789', TO = `${TIN}@${DOMAIN}`, TEST = `000000000@${DOMAIN}`;
const BIR = 'ebirforms-noreply@bir.gov.ph', TESTER = 'ana.tester@mail.example';
const PUSH = 'https://api.buwiz.example/hooks/bir-confirmations';
const REFUSAL = 'Unknown or unconfigured recipient';
const secret = randomBytes(32).toString('base64url');
const now = () => Math.floor(Date.now() / 1000);

// The name service and the Buwiz server, both made up here.
const { privateKey, publicKey } = generateKeyPairSync('rsa', { modulusLength: 2048 });
const record = `v=DKIM1; k=rsa; p=${publicKey.export({ type: 'spki', format: 'der' }).toString('base64')}`;
const names = new Set(['key._domainkey.bir.gov.ph', 'key._domainkey.mail.example']);
let namesUp = true, serverUp = true;
const pushes = [];
async function outside(request) {
  const url = new URL(request.url);
  if (url.hostname === 'cloudflare-dns.com') {
    const name = url.searchParams.get('name');
    if (!namesUp) return Response.json({ Status: 2 });
    const data = record.match(/.{1,255}/g).map((part) => `"${part}"`).join(' ');
    return Response.json(names.has(name) ? { Status: 0, Answer: [{ name, type: 16, TTL: 60, data }] } : { Status: 3 });
  }
  if (request.url !== PUSH) return new Response('no outside network', { status: 418 });
  if (!serverUp) return new Response('down', { status: 502 });
  pushes.push({ headers: Object.fromEntries(request.headers), body: await request.text() });
  return Response.json({ confirmation: { id: 'c-1' } }, { status: 201 });
}

const log = [];
const start = (bindings, name) => new Miniflare(convertV4MiniflareOptions({
  name: 'buwiz-bir-mail', cf: false, host: '127.0.0.1', port: 0, inspectorPort: 0, log: new Log(LogLevel.ERROR),
  handleStructuredLogs: ({ message }) => log.push(String(message)),
  unsafeTriggerHandlers: true,
  resourcePersistencePath: path.join(state, name, 'state'), resourceTmpPath: path.join(state, name, 'tmp'),
  modulesRoot: build,
  modules: [{ type: 'ESModule', path: path.join(build, 'index.js') }, { type: 'CompiledWasm', path: path.join(build, 'index_bg.wasm') }],
  compatibilityDate: /^compatibility_date = "(.+)"/m.exec(settings)[1],
  bindings, r2Buckets: { LETTERS: 'letters' }, outboundService: outside,
}));

/** A letter signed as another mail server signs it. */
function letter(from, to) {
  const headers = {
    From: from, To: to, Date: new Date().toUTCString().replace('GMT', '+0000'), 'Content-Type': 'text/plain; charset=utf-8',
    'Content-Transfer-Encoding': '7bit', 'Message-ID': `<${randomBytes(8).toString('hex')}@${from.split('@')[1]}>`,
  };
  const body = 'File name: 123456789000-1601Cv2018-102026.xml\r\n';
  const lines = Object.entries(headers).map(([name, value]) => `${name}: ${value}\r\n`).join('');
  const digest = createHash('sha256').update(body).digest('base64');
  const unsigned = `DKIM-Signature: v=1; a=rsa-sha256; c=simple/simple; d=${from.split('@')[1]}; s=key; h=${Object.keys(headers).join(':')}; bh=${digest}; b=`;
  const signature = sign('sha256', Buffer.from(lines + unsigned), privateKey).toString('base64');
  return `${unsigned}${signature}\r\n${lines}\r\n${body}`;
}

let worker, base;
async function hand(raw, from, to) {
  const address = `${base}/cdn-cgi/local/email?format=json&from=${encodeURIComponent(from)}&to=${encodeURIComponent(to)}`;
  const answer = await (await worker.dispatchFetch(address, { method: 'POST', body: raw })).json();
  return [answer.outcome, answer.rejectReason ?? null];
}
const clock = async () => {
  const answer = await worker.dispatchFetch(`${base}/cdn-cgi/local/scheduled?cron=${encodeURIComponent('*/5 * * * *')}`);
  assert.ok(answer.ok, await answer.text());
};
const kept = async () => (await (await worker.getR2Bucket('LETTERS')).list({ include: ['customMetadata'] })).objects;
async function step(what, run) {
  const began = performance.now();
  await run();
  console.log(`ok  ${what} (${Math.round(performance.now() - began)} ms)`);
}

const TAKEN = ['ok', null], REFUSED = ['ok', REFUSAL], LATER = ['exception', null];
const complete = { BIR_MAIL_DOMAIN: DOMAIN, BIR_MAIL_PUSH_URL: PUSH, TIN_PUSH_SECRET: secret, TIN_TEST_SENDER: TESTER };
try {
  worker = start(complete, 'on');
  base = `https://${(await worker.ready).host}`;

  await step("the BIR's letter goes to the server, signed", async () => {
    const raw = letter(BIR, TO);
    assert.deepEqual(await hand(raw, BIR, TO), TAKEN);
    const [{ headers, body }] = pushes;
    const { delivery_id, envelope_to, received_at, raw: sent } = JSON.parse(body);
    assert.equal(envelope_to, TO);
    assert.equal(Buffer.from(sent, 'base64').toString(), raw);
    assert.ok(Math.abs(received_at - now()) < 60 && !delivery_id.includes(TIN));
    const expected = createHmac('sha256', secret).update(`${headers['buwiz-timestamp']}.${body}`).digest('hex');
    assert.equal(headers['buwiz-signature'], `sha256=${expected}`);
    assert.equal(headers['content-type'], 'application/json');
    assert.deepEqual(await kept(), []);
  });

  await step("a tester's letter goes to a test TIN and nowhere else", async () => {
    assert.deepEqual(await hand(letter(TESTER, TEST), TESTER, TEST), TAKEN);
    assert.deepEqual(await hand(letter(TESTER, TO), TESTER, TO), REFUSED);
    assert.deepEqual(await hand(letter(BIR, TEST), BIR, TEST), LATER);
    assert.equal(pushes.length, 2);
  });

  await step("a letter in the BIR's name that does not count must come again, and is not kept", async () => {
    const good = letter(BIR, TO);
    for (const [what, raw, to] of [
      ['changed', good.replace('102026', '112026'), TO],
      ['not signed', good.slice(good.indexOf('From:')), TO],
      ['for another TIN', good, `987654321@${DOMAIN}`],
      ['too big', good + 'a'.repeat(131_072), TO],
    ]) assert.deepEqual(await hand(raw, BIR, to), LATER, what);
    assert.deepEqual([await kept(), pushes.length], [[], 2]);
  });

  await step('everything else is refused for good', async () => {
    const lookalike = 'ebirforms-noreply@bir.gov.ph.mail.example';
    assert.deepEqual(await hand(letter(lookalike, TO), lookalike, TO), REFUSED);
    assert.deepEqual(await hand(letter(BIR, `support@${DOMAIN}`), BIR, `support@${DOMAIN}`), REFUSED);
    assert.deepEqual([await kept(), pushes.length], [[], 2]);
  });

  await step('a letter whose key cannot be fetched must come again', async () => {
    namesUp = false;
    assert.deepEqual(await hand(letter(BIR, TO), BIR, TO), LATER);
    namesUp = true;
    assert.deepEqual(await kept(), []);
  });

  await step('a letter waits here while the server is down', async () => {
    serverUp = false;
    const raw = letter(BIR, TO);
    assert.deepEqual(await hand(raw, BIR, TO), TAKEN);
    // The entry that says when it is due, and the letter.
    const [due, waiting, ...others] = await kept();
    assert.deepEqual([due.size, waiting.size, waiting.customMetadata, others], [0, raw.length, { to: TO }, []]);
    assert.equal(due.key.split('/')[1], waiting.key.split('/')[1]);
    serverUp = true;
    // It is due in a minute, so this run leaves it alone.
    await clock();
    assert.equal(pushes.length, 2);
    // The same letter as if two minutes had passed.
    const letters = await worker.getR2Bucket('LETTERS');
    const id = `${now() - 120}-${'0a'.repeat(16)}`;
    await letters.put(`letter/${id}`, raw, { customMetadata: { to: TO } });
    await letters.put(`${String(now() - 60).padStart(12, '0')}/${id}`, '');
    await letters.delete([due.key, waiting.key]);
    await clock();
    assert.equal(pushes.length, 3);
    const pushed = JSON.parse(pushes[2].body);
    assert.deepEqual([pushed.delivery_id, pushed.envelope_to, Buffer.from(pushed.raw, 'base64').toString()], [id, TO, raw]);
    assert.deepEqual(await kept(), []);
  });
  await worker.dispose();

  const { TIN_PUSH_SECRET: _, ...withoutSecret } = complete;
  worker = start(withoutSecret, 'no-secret');
  base = `https://${(await worker.ready).host}`;
  await step("without the secret the BIR's letter waits here", async () => {
    const raw = letter(BIR, TO);
    assert.deepEqual(await hand(raw, BIR, TO), TAKEN);
    assert.deepEqual(await hand(raw.slice(raw.indexOf('From:')), BIR, TO), LATER);
    await clock();
    assert.deepEqual([(await kept()).map(({ size }) => size), pushes.length], [[0, raw.length], 3]);
    assert.ok(log.some((line) => line.includes('TIN_PUSH_SECRET')), 'the log names the setting');
  });
  await worker.dispose();

  const { BIR_MAIL_DOMAIN: __, ...withoutDomain } = complete;
  worker = start(withoutDomain, 'no-domain');
  base = `https://${(await worker.ready).host}`;
  await step('without the domain every letter must come again', async () => {
    assert.deepEqual(await hand(letter(BIR, TO), BIR, TO), LATER);
    assert.deepEqual(await hand(letter(BIR, `support@${DOMAIN}`), BIR, `support@${DOMAIN}`), REFUSED);
    await clock();
    assert.deepEqual([await kept(), pushes.length], [[], 3]);
    assert.ok(log.some((line) => line.includes('BIR_MAIL_DOMAIN')), 'the log names the setting');
  });
  await worker.dispose();

  worker = start({}, 'off');
  base = `https://${(await worker.ready).host}`;
  await step('without its settings it takes nothing', async () => {
    assert.deepEqual(await hand(letter(BIR, TO), BIR, TO), LATER);
    assert.deepEqual(await hand(letter(TESTER, TEST), TESTER, TEST), REFUSED);
    await clock();
    assert.deepEqual([await kept(), pushes.length], [[], 3]);
  });

  await step('the log names no address and no fault of the program', async () => {
    assert.ok(log.length >= 8, log.join('\n'));
    for (const line of log) assert.doesNotMatch(line, /@|\d{9}@|123456789|000000000|1601C|ana\.|panicked|unreachable|not implemented/, line);
  });
} finally {
  await worker?.dispose();
  rmSync(state, { recursive: true, force: true });
}
