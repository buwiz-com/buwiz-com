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
const see = (at) => async (page) => page.locator(at).first().evaluate((part) => part.scrollIntoView({ block: 'center' }));
const step2 = async (page) => { await page.locator('[data-step="1"] [data-next]').click(); await page.waitForTimeout(300); };
const claim = (id) => '/staff/claims/' + id;
const scenes = [
  ['add-details', 'ana', '/tins/new', step2],
  ['add-details-missing', 'ana', '/tins/new', async (page) => { await step2(page); await page.fill('#tin', '723456789'); await page.fill('#registered_name', 'SANTOS, ANA'); await page.check('[name=no_middle_name]'); await page.locator('[data-step="2"] [data-next]').click(); }],
  ['verify', 'ana', '/tins/claims/' + ids.saved + '/verify'],
  ['fix', 'dan', '/tins/claims/' + ids.fix + '/fix'],
  ['claim', 'staff', claim(ids.whole), see('#sx-bir')],
  ['claim-copied', 'staff', claim(ids.whole), async (page) => { await see('#sx-bir')(page); await page.locator('.sx-bir button').nth(1).click(); }],
  ['claim-checked', 'staff', claim(ids.checked), see('#sx-bir')],
  ['claim-no-details', 'staff', claim(ids.bare), see('#sx-bir')],
  ['claim-business', 'staff', claim(ids.business), see('#sx-bir')],
  ['queue', 'staff', '/staff/queue?open=' + ids.whole, see('#sx-bir')],
  ['helper', 'staff', '/device/tin-check'],
  ['helper-elsewhere', 'staff', '/device/tin-check?notice=tin_check_elsewhere'],
  ['helper-done', 'staff', '/device/tin-check?notice=tin_check_approved'],
  ['overview', 'staff', '/staff'],
];
const browser = await chromium.launch({ channel: 'chrome' });
const report = [];
for (const [name, who, address, act] of scenes) for (const size of Object.keys(sizes)) for (const theme of ['light', 'dark']) {
  if (theme === 'dark' && !['add-details', 'claim-checked', 'helper'].includes(name)) continue;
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
    if (name === 'claim-copied') entry.clipboard = await page.evaluate(() => navigator.clipboard.readText());
    await page.screenshot({ path: path.join(out, file) });
    if (/^(verify|fix)$/.test(name) || (name === 'add-details' && phone)) await page.screenshot({ path: path.join(out, file.replace('.png', '-full.png')), fullPage: true });
  } catch (error) { entry.failed = String(error).slice(0, 300); }
  if (told.length) entry.told = [...new Set(told)].slice(0, 5);
  report.push(entry);
  await context.close();
}
writeFileSync(path.join(folder, 'report.json'), JSON.stringify(report, null, 1));
await browser.close();
writeFileSync(path.join(folder, 'done'), '');
