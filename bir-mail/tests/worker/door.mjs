// The built program in Cloudflare's own simulator, for the tests of the whole way of a letter
// (e2e-mail/tests/mail.rs): its push goes to the Buwiz server that the test runs. The name service is made
// up, and nothing leaves this machine.
//
// It prints the port on which it takes its commands, and ends when its input ends.
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, request as httpRequest } from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { Log, LogLevel, Miniflare, Response, convertV4MiniflareOptions } from 'miniflare';

// The server's address, the key of the letters, the shared secret and the tester's address.
const { DOOR_SERVER, DOOR_KEY, DOOR_SECRET, DOOR_TESTER } = process.env;
const PUSH = 'https://api.buwiz.com/hooks/bir-confirmations';
const folder = path.resolve(import.meta.dirname, '../..');
const build = path.join(folder, 'build');
const settings = readFileSync(path.join(folder, 'wrangler.toml'), 'utf8');
const state = mkdtempSync(path.join(tmpdir(), 'buwiz-door-'));
const names = new Set(['made-up._domainkey.bir.gov.ph', 'made-up._domainkey.example.test']);
let serverUp = true, worker, base;

/** Hands a push to the server as it is, at the host that the server knows as its API. */
async function toServer(push) {
  const body = Buffer.from(await push.arrayBuffer());
  const headers = Object.fromEntries(push.headers);
  for (const name of ['connection', 'transfer-encoding', 'content-length']) delete headers[name];
  Object.assign(headers, { host: 'api.localhost:3008', 'content-length': body.length });
  return new Promise((resolve, reject) => {
    const request = httpRequest(`${DOOR_SERVER}/hooks/bir-confirmations`, { method: push.method, headers }, async (answer) => {
      const parts = [];
      for await (const part of answer) parts.push(part);
      resolve(new Response(Buffer.concat(parts), { status: answer.statusCode }));
    });
    request.on('error', reject);
    request.end(body);
  });
}

async function outside(request) {
  const url = new URL(request.url);
  if (url.hostname === 'cloudflare-dns.com') {
    const name = url.searchParams.get('name');
    const data = DOOR_KEY.match(/.{1,255}/g).map((part) => `"${part}"`).join(' ');
    return Response.json(names.has(name) ? { Status: 0, Answer: [{ name, type: 16, TTL: 60, data }] } : { Status: 3 });
  }
  if (request.url !== PUSH) return new Response('no outside network', { status: 418 });
  return serverUp ? toServer(request) : new Response('down', { status: 502 });
}

/** Starts the program with this secret. What it keeps stays from one start to the next. */
async function start(secret) {
  await worker?.dispose();
  worker = new Miniflare(convertV4MiniflareOptions({
    name: 'buwiz-bir-mail', cf: false, host: '127.0.0.1', port: 0, inspectorPort: 0, log: new Log(LogLevel.ERROR),
    handleStructuredLogs: ({ message }) => console.error(String(message)),
    unsafeTriggerHandlers: true,
    resourcePersistencePath: path.join(state, 'state'), resourceTmpPath: path.join(state, 'tmp'),
    modulesRoot: build,
    modules: [{ type: 'ESModule', path: path.join(build, 'index.js') }, { type: 'CompiledWasm', path: path.join(build, 'index_bg.wasm') }],
    compatibilityDate: /^compatibility_date = "(.+)"/m.exec(settings)[1],
    bindings: { BIR_MAIL_DOMAIN: 'buwiz.com', BIR_MAIL_PUSH_URL: PUSH, TIN_PUSH_SECRET: secret, TIN_TEST_SENDER: DOOR_TESTER },
    r2Buckets: { LETTERS: 'letters' }, outboundService: outside,
  }));
  base = `https://${(await worker.ready).host}`;
}

const store = () => worker.getR2Bucket('LETTERS');
const keys = async () => (await (await store()).list()).objects.map(({ key }) => key);
const commands = {
  /** Hands over a letter: what the sending server is told. */
  async '/letter'(query, raw) {
    const address = `${base}/cdn-cgi/local/email?format=json&${query}`;
    const answer = await (await worker.dispatchFetch(address, { method: 'POST', body: raw })).json();
    if (answer.outcome !== 'ok') return 'later';
    return answer.rejectReason ? 'refused' : 'taken';
  },
  /** How many letters wait here. */
  '/kept': async () => (await keys()).filter((key) => key.startsWith('letter/')).length,
  '/server': (query) => { serverUp = query.get('up') === 'yes'; },
  '/secret': (query) => start(query.get('is')),
  /** The scheduled run, as if every letter that waits were due. */
  async '/run'() {
    const letters = await store();
    const due = String(Math.floor(Date.now() / 1000) - 1).padStart(12, '0');
    for (const key of (await keys()).filter((key) => !key.startsWith('letter/'))) {
      await letters.put(`${due}/${key.split('/')[1]}`, '');
      await letters.delete(key);
    }
    const answer = await worker.dispatchFetch(`${base}/cdn-cgi/local/scheduled?cron=${encodeURIComponent('*/5 * * * *')}`);
    if (!answer.ok) throw new Error(await answer.text());
  },
};

await start(DOOR_SECRET);
const door = createServer(async (request, response) => {
  try {
    const parts = [];
    for await (const part of request) parts.push(part);
    const { pathname, searchParams } = new URL(request.url, 'http://door');
    response.end(JSON.stringify(await commands[pathname](searchParams, Buffer.concat(parts)) ?? null));
  } catch (error) {
    response.statusCode = 500;
    response.end(String(error.stack));
  }
});
door.listen(0, '127.0.0.1', () => console.log(door.address().port));
process.stdin.resume().on('end', async () => {
  await worker.dispose();
  rmSync(state, { recursive: true, force: true });
  process.exit(0);
});
