import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { chromium } from 'playwright-core';
const folder = process.env.SHOTS, base = 'http://forms.localhost:3008';
for (let wait = 0; !existsSync(path.join(folder, 'scenes.json')); wait++) {
  if (wait > 1200) throw new Error('the server never started');
  await new Promise((done) => setTimeout(done, 1000));
}
await new Promise((done) => setTimeout(done, 1000));
const paths = JSON.parse(readFileSync(path.join(folder, 'scenes.json'), 'utf8'));
const out = path.join(folder, 'pictures');
mkdirSync(out, { recursive: true });
const sizes = { wide: { width: 1280, height: 900 }, phone: { width: 390, height: 844 } };
const browser = await chromium.launch({ channel: 'chrome' });
const report = [], words = [];
const dark = ['/bir-forms', '/bir-deadlines', '/ebirforms-mac-iphone-android', '/bir-forms/1701q'];
for (const address of ['/ebirforms-mac-iphone-android', '/bir-deadlines', '/bir-forms/0619e', '/bir-forms/0619f']) for (const size of Object.keys(sizes)) for (const theme of ['light', 'dark']) {
  if (theme === 'dark' && !dark.includes(address)) continue;
  const phone = size === 'phone';
  const context = await browser.newContext({ viewport: sizes[size], deviceScaleFactor: 1.5, colorScheme: theme, isMobile: phone, hasTouch: phone, locale: 'en-PH', timezoneId: 'Asia/Manila', reducedMotion: 'reduce' });
  const page = await context.newPage();
  const file = [address === '/' ? 'home-footer' : address.slice(1).replaceAll('/', '-'), size, theme].join('-') + '.png';
  const entry = { file };
  const told = [];
  page.on('console', (message) => { if (['error', 'warning'].includes(message.type())) told.push(message.text()); });
  try {
    entry.status = (await page.goto(base + address, { waitUntil: 'load', timeout: 30000 })).status();
    await page.waitForTimeout(300);
    entry.sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
    if (address === '/') await page.locator('footer').screenshot({ path: path.join(out, file) });
    else await page.screenshot({ path: path.join(out, file), fullPage: true });
    if (size === 'wide' && theme === 'light') {
      const said = await page.evaluate(() => ({ title: document.title, description: document.querySelector('meta[name=description]').content, text: (document.querySelector('article') || document.querySelector('footer')).innerText }));
      words.push('## ' + address, '', 'Title: ' + said.title, 'Description: ' + said.description, '', said.text, '');
    }
  } catch (error) { entry.failed = String(error).slice(0, 300); }
  if (told.length) entry.told = [...new Set(told)].slice(0, 5);
  report.push(entry);
  await context.close();
}
writeFileSync(path.join(folder, 'words.md'), words.join('\n'));
writeFileSync(path.join(folder, 'report.json'), JSON.stringify(report, null, 1));
await browser.close();
writeFileSync(path.join(folder, 'done'), '');
