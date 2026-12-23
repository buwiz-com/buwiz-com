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

const sizes = {
  wide: { width: 1280, height: 820 }, tablet: { width: 820, height: 1100 }, phone: { width: 390, height: 844 },
  small: { width: 360, height: 640 }, land: { width: 844, height: 390 },
};
const touch = ['phone', 'small', 'land'];
const NOBODY = '00000000-0000-4000-8000-000000000000';
// name, person, address, sizes, themes, what to do before the picture
const both = ['light', 'dark'], light = ['light'];
const copyBox = (id) => async (page) => { const box = page.locator('#copy-' + id); if (!(await box.evaluate((at) => at.open))) await box.locator('summary').click(); await box.scrollIntoViewIfNeeded(); };
const scenes = [
  ['copy-folded', 'rosa', '/tins', ['wide', 'tablet', 'phone', 'small'], both],
  ['copy-off', 'rosa', '/tins', ['wide', 'phone', 'small'], both, copyBox(ids.copy_off)],
  ['copy-waiting', 'rosa', '/tins', ['wide', 'phone', 'small'], light, copyBox(ids.copy_waiting)],
  ['copy-on', 'rosa', '/tins', ['wide', 'phone'], light, copyBox(ids.copy_on)],
  ['copy-code', 'rosa', '/tins', ['wide', 'phone', 'small'], both, async (page) => {
    const box = page.locator('#copy-' + ids.copy_off);
    if (await box.locator('input[name="code"]').count()) return page.goto(page.url() + '#copy-' + ids.copy_off);
    await box.locator('summary').click();
    await box.locator('input[name="email"]').fill('accounts@example.test');
    await box.locator('button', { hasText: 'Send the code' }).click();
    await box.locator('input[name="code"]').waitFor();
  }],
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
  ['whose', 'juana', '/mail', ['tablet'], both, async (page) => { await page.locator('.mail-whose summary').click(); }],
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
  ['many-new', 'nora', '/mail', ['wide', 'phone', 'small'], light],
  ['many-new-tins', 'nora', '/tins', ['small'], both],
  ['gone-letter', 'juana', '/mail?letter=' + NOBODY, ['wide', 'tablet', 'phone'], both],
  ['gone-box', 'juana', '/mail/' + NOBODY, ['wide', 'phone'], light],
  ['land-all', 'juana', '/mail', ['land'], light],
  ['land-search', 'juana', '/mail?q=1601C', ['land'], light],
  ['land-letter', 'juana', '/mail?letter=' + ids.open, ['land'], light],
  ['privacy', 'juana', 'http://forms.localhost:3008/privacy', ['wide', 'phone'], light, async (page) => { await page.locator('h2', { hasText: /^4\./ }).evaluate((at) => at.scrollIntoView(true)); }],
  ['my-tins', 'juana', '/tins', ['wide', 'phone'], both, async (page) => { await page.locator('.mail-switch').first().scrollIntoViewIfNeeded(); }],
];
// The same addresses without JavaScript: the pages must work as they are.
const plain = [
  ['all', 'juana', '/mail', ['wide', 'phone'], light],
  ['box', 'juana', '/mail/' + ids.bakery, ['wide', 'phone'], light],
  ['letter', 'juana', '/mail?letter=' + ids.open, ['wide', 'phone'], light],
  ['firm', 'firm', '/mail', ['phone'], light],
  ['firm-find', 'firm', '/mail?find=cruz', ['phone'], light],
];

// What a picture does not say in numbers: places to press that are small, words
// that are faint, words that are cut, and the height of the header.
function measure(small) {
  const paint = Object.assign(document.createElement('canvas'), { width: 1, height: 1 }).getContext('2d', { willReadFrequently: true });
  const rgba = (color) => { paint.clearRect(0, 0, 1, 1); paint.fillStyle = color; paint.fillRect(0, 0, 1, 1); return [...paint.getImageData(0, 0, 1, 1).data]; };
  const over = (top, under) => [0, 1, 2].map((at) => (top[at] * top[3] + under[at] * (255 - top[3])) / 255).concat(255);
  const light = (color) => { const [r, g, b] = color.map((part) => { const value = part / 255; return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4; }); return 0.2126 * r + 0.7152 * g + 0.0722 * b; };
  const shows = (at) => {
    if (!at.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) || at.closest('[inert]')) return null;
    for (let up = at; up; up = up.parentElement) if (getComputedStyle(up).clipPath !== 'none') return null;
    const box = at.getBoundingClientRect();
    return box.width > 1 && box.height > 1 ? box : null;
  };
  const name = (at) => at.tagName.toLowerCase() + '.' + String(at.className.baseVal ?? at.className).trim().replace(/\s+/g, '.') + ' "' + at.textContent.trim().replace(/\s+/g, ' ').slice(0, 30) + '"';
  const found = new Set();
  if (small) for (const at of document.querySelectorAll('a, button, summary, input:not([type=hidden])')) {
    const box = shows(at);
    if (!box || at.closest('p, footer, li p')) continue;
    const [x, y] = [box.x + box.width / 2, box.y + box.height / 2];
    const takes = (dx, dy) => { const top = document.elementFromPoint(x + dx, y + dy); return Boolean(top) && at.contains(top); };
    const tall = box.height >= 43.5 || (takes(0, -21.5) && takes(0, 21.5)), broad = box.width >= 43.5 || (takes(-21.5, 0) && takes(21.5, 0));
    if (!tall || !broad) found.add('small ' + name(at) + ' ' + Math.round(box.width) + 'x' + Math.round(box.height));
  }
  const words = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  while (words.nextNode()) {
    const at = words.currentNode.parentElement;
    if (!words.currentNode.data.trim() || !shows(at) || at.closest('.off, [disabled]')) continue;
    const style = getComputedStyle(at);
    const grounds = [];
    let picture = false;
    for (let up = at; up; up = up.parentElement) {
      const own = getComputedStyle(up);
      if (own.backgroundImage !== 'none') { picture = true; break; }
      const color = rgba(own.backgroundColor);
      if (color[3]) grounds.push(color);
      if (color[3] === 255) break;
    }
    if (!picture) {
      const under = grounds.reduceRight((result, color) => over(color, result), [255, 255, 255, 255]);
      const [one, two] = [light(over(rgba(style.color), under)), light(under)];
      const ratio = (Math.max(one, two) + 0.05) / (Math.min(one, two) + 0.05);
      const size = parseFloat(style.fontSize), large = size >= 24 || (size >= 18.66 && Number(style.fontWeight) >= 700) || at.matches('.icon');
      if (ratio < (large ? 3 : 4.5)) found.add('faint ' + name(at) + ' ' + ratio.toFixed(2));
    }
    if (style.overflow !== 'visible' && !at.matches('.icon') && (at.scrollWidth > at.clientWidth + 1 || at.scrollHeight > at.clientHeight + 1)) found.add('cut ' + name(at));
  }
  const header = document.querySelector('header.top');
  return { header: header ? Math.round(header.getBoundingClientRect().height) : null, found: [...found] };
}

const browser = await chromium.launch({ channel: 'chrome' });
const report = [];
const problems = new Map();
async function person(page, who) {
  const [cookie, value] = people[who].split('=');
  await page.context().addCookies([{ name: cookie, value, domain: 'account.localhost', path: '/' }]);
}
async function take(list, javaScriptEnabled) {
  for (const [name, who, address, where, themes, act] of list) for (const size of where) for (const theme of themes) {
    const phone = touch.includes(size);
    const context = await browser.newContext({
      viewport: sizes[size], deviceScaleFactor: 2, colorScheme: theme, isMobile: phone, hasTouch: phone,
      javaScriptEnabled, locale: 'en-PH', timezoneId: 'Asia/Manila', reducedMotion: 'reduce',
    });
    const page = await context.newPage();
    await person(page, who);
    const told = [];
    page.on('console', (message) => { if (['error', 'warning'].includes(message.type()) && !(name.startsWith('gone-') && message.text().includes('404'))) told.push(message.text()); });
    page.on('pageerror', (error) => told.push(String(error)));
    const file = [javaScriptEnabled ? '' : 'plain-', name, '-', size, '-', theme, '.png'].join('');
    const entry = { file, address: address.replace(/[0-9a-f-]{36}/g, 'id'), size, theme };
    try {
      const answer = await page.goto(new URL(address, base).href, { waitUntil: 'networkidle', timeout: 30000 });
      entry.status = answer.status();
      if (act) await act(page);
      await page.waitForTimeout(350);
      entry.sideways = await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
      const { header, found } = await page.evaluate(measure, phone);
      entry.header = header;
      for (const problem of found) problems.set(problem, [...(problems.get(problem) || []), file.replace('.png', '')]);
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
// Walks through Mail as a person does them, on a computer and on a phone.
const walks = [];
async function walk(name, who, places, steps) {
  for (const size of places) {
    const phone = touch.includes(size);
    const context = await browser.newContext({ viewport: sizes[size], isMobile: phone, hasTouch: phone, locale: 'en-PH', timezoneId: 'Asia/Manila', reducedMotion: 'reduce' });
    const page = await context.newPage();
    page.setDefaultTimeout(10000);
    await person(page, who);
    const seen = [];
    const go = {
      page, phone,
      check(what, is, should) { seen.push(JSON.stringify(is) === JSON.stringify(should) ? { what } : { what, is, should }); },
      to: (address) => page.goto(new URL(address, base).href, { waitUntil: 'networkidle' }),
      press: (at) => (phone ? at.tap() : at.click()),
      where: () => page.evaluate(() => location.pathname + location.search),
      row: (id) => page.locator('a[data-letter="' + id + '"]'),
      rows: () => page.$$eval('a.mail-row', (rows) => rows.map((row) => row.dataset.letter)),
      top: (id) => page.evaluate((id) => Math.round(document.querySelector('a[data-letter="' + id + '"]').getBoundingClientRect().top), id),
      // The letter of the address is the one on the screen.
      opened: (id) => page.waitForFunction((id) => location.search.includes('letter=' + id) && document.querySelector('.mail-paper')?.dataset.paper === id && document.activeElement.hasAttribute('data-mail-heading'), id),
      // The list is back: no letter in the address and none over the page.
      list: async () => { await page.waitForFunction(() => !location.search.includes('letter=') && !document.querySelector('[data-mail].mail-opened')); await page.waitForTimeout(400); },
      // Which row has the keyboard, and whether the list takes presses.
      row_at: () => page.evaluate(() => document.activeElement.dataset.letter || document.activeElement.tagName),
      free: () => page.evaluate(() => !document.querySelector('[data-mail-part="list"]').closest('[inert]')),
      async close() { await (phone ? page.locator('[data-mail-close]:visible').tap() : page.keyboard.press('Escape')); },
    };
    try { await steps(go); } catch (error) { seen.push({ what: 'the walk ends', is: String(error).slice(0, 400), should: 'no fault', at: await go.where().catch(() => '') }); }
    walks.push({ name, size, seen });
    await context.close();
  }
}
// First what needs a sign-in of the last ten minutes.
await walk('a copy of the confirmations', 'tess', ['wide', 'phone'], async (go) => {
  await go.to('/tins');
  const box = go.page.locator('.tin-copy').nth(go.phone ? 3 : 2);
  const id = await box.getAttribute('id');
  go.check('no code is asked for', await box.locator('input[name="code"]').count(), 0);
  await go.press(box.locator('summary'));
  await box.locator('input[name="email"]').fill('accounts@example.test');
  await go.press(box.locator('button', { hasText: 'Send the code' }));
  await go.page.waitForURL((url) => url.hash === '#' + id);
  await go.page.waitForTimeout(400);
  const field = box.locator('input[name="code"]');
  const at = await field.boundingBox();
  go.check('the field for the code is on the screen', at.y > 0 && at.y + at.height < go.page.viewportSize().height, true);
  go.check('it says where the code went', await box.locator('.tin-copy-panel p').first().textContent(), 'We mailed a 6-digit code to a***@example.test. It works for 10 minutes.');
  go.check('no other box asks for it', await go.page.locator('.tin-copy input[name="code"]').count(), go.phone ? 2 : 1);
  await field.fill('000000');
  await go.press(box.locator('button', { hasText: 'Confirm' }));
  await go.page.waitForURL(/code_invalid/);
  go.check('still there after a wrong code', await box.locator('input[name="code"]').isVisible(), true);
});
// A letter that is opened is read, so the lists come first in each round.
await take(scenes.filter(([name]) => !/letter|original/.test(name)), true);
await take(plain.filter(([name]) => name !== 'letter'), false);
await take(scenes.filter(([name]) => /letter|original/.test(name)), true);
await take(plain.filter(([name]) => name === 'letter'), false);

const everywhere = ['wide', 'tablet', 'phone'];
await walk('a letter, and one step back', 'gil', everywhere, async (go) => {
  await go.to('/tins');
  await go.to('/mail');
  const id = (await go.rows())[8];
  await go.row(id).scrollIntoViewIfNeeded();
  const top = await go.top(id);
  await go.press(go.row(id));
  await go.opened(id);
  await go.page.goBack();
  await go.list();
  go.check('the list', await go.where(), '/mail');
  go.check('the keyboard is on the letter that was read', await go.row_at(), id);
  go.check('the list takes presses', await go.free(), true);
  go.check('the list stands where it stood', Math.abs((await go.top(id)) - top) < 3, true);
  await go.page.goForward();
  await go.opened(id);
  await go.page.goBack();
  await go.list();
  await go.page.goBack();
  await go.page.waitForURL('**/tins');
  go.check('one more step leaves', await go.where(), '/tins');
});
await walk('a letter, closed', 'gil', everywhere, async (go) => {
  await go.to('/tins');
  await go.to('/mail');
  const id = (await go.rows())[5];
  await go.press(go.row(id));
  await go.opened(id);
  await go.close();
  await go.list();
  go.check('the list', await go.where(), '/mail');
  go.check('the keyboard is on the letter that was read', await go.row_at(), id);
  await go.page.goBack();
  await go.page.waitForURL('**/tins');
  go.check('one step back leaves', await go.where(), '/tins');
});
await walk('several letters, and one step back', 'gil', everywhere, async (go) => {
  await go.to('/tins');
  await go.to('/mail');
  const ids = await go.rows();
  await go.press(go.row(ids[1]));
  await go.opened(ids[1]);
  for (const id of [ids[2], ids[3]]) {
    await go.press(go.phone ? go.page.locator('[data-mail-next]:visible') : go.row(id));
    await go.opened(id);
  }
  await go.page.goBack();
  await go.list();
  go.check('the list', await go.where(), '/mail');
  go.check('the keyboard is on the last letter', await go.row_at(), ids[3]);
  await go.page.goBack();
  await go.page.waitForURL('**/tins');
  go.check('one more step leaves', await go.where(), '/tins');
});
await walk('past the last letter of a list', 'gil', ['phone'], async (go) => {
  await go.to('/mail');
  const ids = await go.rows();
  await go.press(go.row(ids[49]));
  await go.opened(ids[49]);
  await go.press(go.page.locator('[data-mail-next]:visible'));
  await go.page.waitForFunction((id) => ![null, id].includes(new URLSearchParams(location.search).get('letter')), ids[49]);
  const next = await go.page.evaluate(() => new URLSearchParams(location.search).get('letter'));
  go.check('a letter that was not in the list', ids.includes(next), false);
  await go.opened(next);
  await go.close();
  await go.list();
  go.check('the list it stands in', (await go.rows())[0], next);
  go.check('the keyboard is on it', await go.row_at(), next);
  await go.page.goBack();
  await go.page.waitForFunction((id) => document.querySelector('a.mail-row')?.dataset.letter === id, ids[0]);
  go.check('back on the first list', await go.where(), '/mail');
});
await walk('a press while the next card comes in', 'juana', ['phone'], async (go) => {
  await go.to('/mail');
  const before = await go.rows();
  await go.page.route('**/mail/*', async (route) => { await new Promise((done) => setTimeout(done, 1500)); await route.continue(); });
  const card = go.page.locator('.mail-card').nth(1);
  const box = new URL(await card.locator('a').getAttribute('href'), base).pathname;
  await go.page.evaluate(() => { const strip = document.querySelector('.mail-cards'); strip.scrollTo({ left: document.querySelectorAll('.mail-card')[1].offsetLeft - 14 }); });
  await go.page.waitForTimeout(400);
  const place = await go.row(before[0]).boundingBox();
  await go.page.touchscreen.tap(place.x + 60, place.y + place.height / 2);
  await go.page.waitForFunction((box) => location.pathname === box, box);
  await go.page.waitForTimeout(600);
  go.check('the box of the card, no letter', await go.where(), box);
  go.check('the list takes presses', await go.free(), true);
  const id = (await go.rows())[0];
  await go.press(go.row(id));
  await go.opened(id);
  await go.page.goBack();
  await go.list();
  go.check('one step back is its list', await go.where(), box);
});
await walk('a letter that is gone', 'juana', everywhere, async (go) => {
  await go.to('/tins');
  await go.to('/mail?letter=' + NOBODY);
  go.check('the line', await go.page.locator('.mail-lost:visible').textContent(), 'This letter is no longer here.');
  go.check('the address of the list', await go.where(), '/mail');
  const id = (await go.rows())[2];
  await go.press(go.row(id));
  await go.opened(id);
  go.check('the line is gone', await go.page.locator('.mail-lost').count(), 0);
  await go.page.goBack();
  await go.list();
  go.check('one step back is the list', await go.where(), '/mail');
  await go.page.goBack();
  await go.page.waitForURL('**/tins');
  go.check('one more step leaves', await go.where(), '/tins');
});
await walk('the keyboard alone', 'juana', ['wide'], async (go) => {
  await go.to('/mail');
  const id = (await go.rows())[3];
  await go.row(id).focus();
  await go.page.keyboard.press('Enter');
  await go.opened(id);
  await go.page.keyboard.press('Escape');
  await go.list();
  go.check('the keyboard is back on the row', await go.row_at(), id);
});
await walk('a search on a phone', 'juana', ['phone'], async (go) => {
  await go.to('/mail');
  await go.press(go.page.locator('.mail-find summary'));
  await go.page.waitForFunction(() => document.activeElement.name === 'q');
  await go.page.keyboard.type('2550Q');
  await go.page.keyboard.press('Enter');
  await go.page.waitForURL('**/mail?q=2550Q');
  const ids = await go.rows();
  go.check('one letter', ids.length, 1);
  await go.page.waitForTimeout(400);
  go.check('the field does not ask for the keyboard again', await go.row_at(), 'BODY');
  await go.press(go.row(ids[0]));
  await go.opened(ids[0]);
  await go.close();
  await go.list();
  go.check('the search is still there', await go.where(), '/mail?q=2550Q');
  await go.press(go.page.locator('.mail-find summary'));
  await go.page.waitForFunction(() => location.search === '');
  go.check('all letters again', (await go.rows()).length > 5, true);
});
await walk('one of many clients on a phone', 'firm', ['phone'], async (go) => {
  await go.to('/mail');
  await go.press(go.page.locator('.mail-whose summary'));
  await go.page.locator('.mail-whose input[name="find"]').fill('cruz');
  const clients = go.page.locator('.mail-whose-panel .mail-box:visible');
  go.check('one client', await clients.count(), 1);
  await go.press(clients.first());
  await go.page.waitForURL('**/mail/*');
  await go.page.waitForTimeout(400);
  go.check('their card is the one on the screen', await go.page.evaluate(() => {
    const strip = document.querySelector('.mail-cards').getBoundingClientRect();
    return Math.abs(document.querySelector('.mail-card:has(a[aria-current])').getBoundingClientRect().left - strip.left - 14) < 4;
  }), true);
});
await browser.close();
writeFileSync(path.join(folder, 'report.json'), JSON.stringify({ report, walks, problems: [...problems] }, null, 1));
writeFileSync(path.join(folder, 'done'), '');
const bad = report.filter((entry) => entry.failed || entry.status !== (entry.file.includes('gone-') ? 404 : 200) || entry.sideways > 0 || entry.told);
console.log(report.length + ' pictures; to look at: ' + JSON.stringify(bad, null, 1));
console.log('headers: ' + JSON.stringify([...new Set(report.map((entry) => entry.size + ' ' + entry.header))]));
for (const [problem, files] of problems) console.log('MEASURED ' + problem + ' | ' + files.length + ': ' + files.slice(0, 3).join(', '));
let wrong = 0;
for (const { name, size, seen } of walks) for (const { what, ...more } of seen) {
  if ('is' in more) wrong += 1;
  console.log(('is' in more ? 'WRONG ' : 'right ') + name + ', ' + size + ': ' + what + ('is' in more ? ' ' + JSON.stringify(more) : ''));
}
console.log('walks: ' + walks.length + ', wrong: ' + wrong);
if (wrong) process.exitCode = 1;
