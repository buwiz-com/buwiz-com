// Takes the pictures in the runner's own Chrome. tests/shots.rs serves the pages.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { chromium } from 'playwright-core';

const folder = process.env.SHOTS, base = 'http://account.localhost:3008';
for (let wait = 0; !existsSync(path.join(folder, 'scenes.json')); wait++) {
  if (wait > 1200) throw new Error('the server never started');
  await new Promise((done) => setTimeout(done, 1000));
}
const { people, ids } = JSON.parse(readFileSync(path.join(folder, 'scenes.json'), 'utf8'));
const out = path.join(folder, 'pictures');
mkdirSync(out, { recursive: true });
const sizes = { wide: { width: 1280, height: 900 }, phone: { width: 390, height: 844 } };
const chooser = (n) => 'details:has(form[action$="/returns"]) >> nth=' + n;
const open = (n, pick) => async (page) => {
  const part = page.locator(chooser(n));
  await part.locator('summary').click();
  if (pick) await part.locator('input[name=view][value=' + pick + ']').evaluate((input) => input.click());
  await page.waitForTimeout(300);
  await part.evaluate((it) => it.scrollIntoView({ block: 'center' }));
};
const see = async (page) => page.locator(chooser(0)).evaluate((it) => it.scrollIntoView({ block: 'center' }));
const saved = async (page) => { await open(0, 'all')(page); await page.locator(chooser(0)).locator('button[type=submit]').click(); await page.waitForLoadState('networkidle'); };
const scenes = [
  ['closed', 'ana', '/tins', see],
  ['open-nothing', 'ana', '/tins', open(0)],
  ['open-forms', 'ana', '/tins', open(1)],
  ['open-all', 'ana', '/tins', open(2)],
  ['no-form', 'ana', '/tins?notice=share_returns_no_form', async () => {}],
  ['not-on', 'ben', '/tins', async () => {}],
  ['saved', 'ana', '/tins', saved],
];
const browser = await chromium.launch({ channel: 'chrome' });
const report = [];
for (const [name, who, address, act] of scenes) for (const size of Object.keys(sizes)) for (const theme of ['light', 'dark']) {
  if (theme === 'dark' && !['open-forms', 'closed'].includes(name)) continue;
  const phone = size === 'phone';
  const context = await browser.newContext({ viewport: sizes[size], deviceScaleFactor: 1.5, colorScheme: theme, isMobile: phone, hasTouch: phone, locale: 'en-PH', timezoneId: 'Asia/Manila', reducedMotion: 'reduce', permissions: ['clipboard-read', 'clipboard-write'] });
  const page = await context.newPage();
  const [cookie, value] = people[who].split('=');
  await context.addCookies([{ name: cookie, value, domain: 'account.localhost', path: '/' }]);
  const told = [];
  page.on('console', (message) => { if (['error', 'warning'].includes(message.type())) told.push(message.text()); });
  page.on('pageerror', (error) => told.push(String(error)));
  const file = [name, size, theme].join('-') + '.png';
  const entry = { file };
  try {
    entry.status = (await page.goto(new URL(address, base).href, { waitUntil: 'networkidle', timeout: 30000 })).status();
    if (act) await act(page);
    await page.waitForTimeout(350);
    entry.sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    await page.screenshot({ path: path.join(out, file) });
    if (name === 'open-forms') await page.screenshot({ path: path.join(out, file.replace('.png', '-full.png')), fullPage: true });
  } catch (error) { entry.failed = String(error).slice(0, 300); }
  if (told.length) entry.told = [...new Set(told)].slice(0, 5);
  report.push(entry);
  await context.close();
}
writeFileSync(path.join(folder, 'report.json'), JSON.stringify(report, null, 1));
await browser.close();
writeFileSync(path.join(folder, 'done'), '');