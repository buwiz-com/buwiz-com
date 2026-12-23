// Takes the pictures of Mail in the runner's own Chrome. tests/shots.rs serves the pages.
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

const WIDE = { width: 1280, height: 820 }, TABLET = { width: 820, height: 1100 }, PHONE = { width: 390, height: 844 }, SMALL = { width: 360, height: 640 };
const sizes = { wide: WIDE, tablet: TABLET, phone: PHONE, small: SMALL };
// name, person, address, sizes, themes, what to do before the picture
const both = ['light', 'dark'], light = ['light'];
const scenes = [
  ['all', 'juana', '/mail', ['wide', 'tablet', 'phone', 'small'], both],
  ['box', 'juana', '/mail/' + ids.bakery, ['wide', 'tablet', 'phone', 'small'], both],
  ['branch', 'juana', '/mail/' + ids.bakery + '?branch=00003', ['wide', 'phone'], light],
  ['letter', 'juana', '/mail?letter=' + ids.open, ['wide', 'tablet', 'phone', 'small'], both],
  ['letter-end', 'juana', '/mail?letter=' + ids.open, ['phone'], light, async (page) => { await page.evaluate(() => { for (const part of document.querySelectorAll('*')) part.scrollTop = part.scrollHeight; }); }],
  ['original', 'juana', '/mail?letter=' + ids.open, ['wide', 'phone'], both, async (page) => { await page.locator('[data-view="original"]:visible').first().click(); }],
  ['waiting', 'juana', '/mail?waiting=1', ['wide', 'phone'], light],
  ['long-name', 'juana', '/mail/' + ids.catering, ['wide', 'phone', 'small'], light],
  ['locked', 'juana', '/mail/' + ids.unverified, ['wide', 'phone'], both],
  ['pending', 'juana', '/mail/' + ids.pending, ['wide', 'phone'], light],
  ['fix', 'juana', '/mail/' + ids.fix, ['wide', 'phone'], light],
  ['lent', 'juana', '/mail/' + ids.reyes, ['wide', 'phone'], light],
  ['whose', 'juana', '/mail', ['tablet', 'phone', 'small'], both, async (page) => { await page.locator('.mail-whose summary').click(); }],
  ['search', 'juana', '/mail?q=1601C', ['wide', 'phone'], light],
  ['nothing-found', 'juana', '/mail?q=zebra', ['wide', 'phone'], light],
  ['empty', 'ben', '/mail', ['wide', 'phone'], both],
  ['one-locked', 'eva', '/mail', ['wide', 'phone'], light],
  ['no-tin', 'cora', '/mail', ['wide', 'phone'], light],
  ['many-letters', 'gil', '/mail', ['wide', 'phone'], light, async (page) => { await page.evaluate(() => { for (const part of document.querySelectorAll('*')) part.scrollTop = part.scrollHeight; }); }],
  ['firm', 'firm', '/mail', ['wide', 'phone', 'small'], both],
  ['firm-whose', 'firm', '/mail', ['phone', 'small'], light, async (page) => { await page.locator('.mail-whose summary').click(); }],
  ['practice', 'pia', '/mail', ['wide', 'phone'], both],
  ['practice-letter', 'pia', '/mail?letter=' + ids.test, ['wide', 'phone'], light],
  ['my-tins', 'juana', '/tins', ['wide', 'phone'], both, async (page) => { await page.locator('.mail-switch').first().scrollIntoViewIfNeeded(); }],
];
// The same addresses without JavaScript: the pages must work as they are.
const plain = [
  ['all', 'juana', '/mail', ['wide', 'phone'], light],
  ['box', 'juana', '/mail/' + ids.bakery, ['wide', 'phone'], light],
  ['letter', 'juana', '/mail?letter=' + ids.open, ['wide', 'phone'], light],
  ['firm', 'firm', '/mail', ['phone'], light],
];

const browser = await chromium.launch({ channel: 'chrome' });
const report = [];
async function take(list, javaScriptEnabled) {
  for (const [name, person, address, where, themes, act] of list) for (const size of where) for (const theme of themes) {
    const phone = size === 'phone' || size === 'small';
    const context = await browser.newContext({
      viewport: sizes[size], deviceScaleFactor: 2, colorScheme: theme, isMobile: phone, hasTouch: phone,
      javaScriptEnabled, locale: 'en-PH', timezoneId: 'Asia/Manila', reducedMotion: 'reduce',
    });
    const [cookie, value] = people[person].split('=');
    await context.addCookies([{ name: cookie, value, domain: 'account.localhost', path: '/' }]);
    const page = await context.newPage();
    const told = [];
    page.on('console', (message) => { if (['error', 'warning'].includes(message.type())) told.push(message.text()); });
    page.on('pageerror', (error) => told.push(String(error)));
    const file = [javaScriptEnabled ? '' : 'plain-', name, '-', size, '-', theme, '.png'].join('');
    const entry = { file, address: address.replace(/[0-9a-f-]{36}/g, 'id'), size, theme };
    try {
      const answer = await page.goto(base + address, { waitUntil: 'networkidle', timeout: 30000 });
      entry.status = answer.status();
      if (act) await act(page);
      await page.waitForTimeout(350);
      entry.sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      await page.screenshot({ path: path.join(out, file) });
      if (['all', 'box', 'firm', 'my-tins', 'letter'].includes(name) && theme === 'light' && javaScriptEnabled) {
        await page.screenshot({ path: path.join(out, file.replace('.png', '-full.png')), fullPage: true });
      }
    } catch (error) {
      entry.failed = String(error).slice(0, 300);
    }
    if (told.length) entry.told = [...new Set(told)].slice(0, 5);
    report.push(entry);
    await context.close();
  }
}
// A letter that is opened is read, so the lists come first in each round.
await take(scenes.filter(([name]) => !/letter|original/.test(name)), true);
await take(plain.filter(([name]) => name !== 'letter'), false);
await take(scenes.filter(([name]) => /letter|original/.test(name)), true);
await take(plain.filter(([name]) => name === 'letter'), false);
await browser.close();
writeFileSync(path.join(folder, 'report.json'), JSON.stringify(report, null, 1));
writeFileSync(path.join(folder, 'done'), '');
const bad = report.filter((entry) => entry.failed || entry.status !== 200 || entry.sideways > 0 || entry.told);
console.log(report.length + ' pictures; to look at: ' + JSON.stringify(bad, null, 1));
