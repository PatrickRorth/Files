// Looking around: folders, tabs, keyboard, views, the right-click menu, and what Files remembers.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, retry } from './app.mjs';

let app;
const TREE = {'big.txt':'x'.repeat(5000), 'cat.txt':'cat', 'small.txt':'x', '.env':'x', sub:{deep:{'bottom.txt':'x'}, 'in sub.txt':'x'}, other:{'in other.txt':'x'}};
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

test('folders open, and Back, Forward and Up work', async () => {
  await app.item('sub', {count:2});
  await app.see('in sub.txt');
  await app.item('deep', {count:2});
  await app.see('bottom.txt');
  await app.key('Alt+ArrowLeft');
  await app.see('in sub.txt');
  await app.key('Alt+ArrowRight');
  await app.see('bottom.txt');
  await app.key('Alt+ArrowUp');
  await app.see('in sub.txt');
  await app.key('Alt+ArrowUp');
  await app.see('cat.txt');
  assert.deepEqual((await app.names()).slice(0, 2), ['other', 'sub'], 'folders come first');
});

test('hidden files show only when asked', async () => {
  execFileSync('attrib', ['+H', path.join(app.dir, 'cat.txt')]);
  await app.key('F5');
  await app.notSee('cat.txt');
  await app.key('Ctrl+H');
  await app.see('cat.txt');
  await app.key('Ctrl+H');
  await app.notSee('cat.txt');
});

test('a folder that isn’t there gives an explanation', async () => {
  await app.key('Ctrl+L');
  await app.type(path.join(app.dir, 'nowhere'));
  await app.key('Enter');
  await app.message('can’t find');
  await app.see('cat.txt');
  await app.goto(path.join(app.dir, 'other'));
  fs.rmSync(path.join(app.dir, 'other'), {recursive:true});
  await app.key('F5');
  await app.until(() => document.querySelector('#main').innerText.includes('Can’t open this location'), 'the explanation');
});

test('double-click opens a file, one click only selects it', async () => {
  await app.select('cat.txt');
  assert.deepEqual(app.opened, []);
  await app.item('cat.txt', {count:2});
  await retry('the file to be opened', 5000, () => app.opened.length);
  assert.deepEqual(app.opened, [path.join(app.dir, 'cat.txt')]);
});

test('sizes are written right', async () => {
  // 200 KB was once shown as "2 KB".
  for (const [bytes, shown] of [[999, '999 B'], [1536, '1.5 KB'], [10240, '10 KB'], [102400, '100 KB'], [204800, '200 KB'], [1048576, '1 MB']]) fs.writeFileSync(path.join(app.dir, `${shown}.bin`), Buffer.alloc(bytes));
  await app.see('1 MB.bin');
  await app.key('F5');
  for (const n of ['999 B', '1.5 KB', '10 KB', '100 KB', '200 KB', '1 MB']) await app.until((name, size) => [...document.querySelectorAll('#main .item')].find(e => e.dataset.key.endsWith('\\' + name))?.querySelector('[data-lv="size"]').innerText === size, `the size ${n}`, `${n}.bin`, n);
});

test('the keyboard moves through the list', async () => {
  const picked = n => app.until(n => [...document.querySelectorAll('#main .item.sel')].map(e => e.dataset.key.split('\\').pop()).join() === n, `only ${n} selected`, n);
  await app.key('Ctrl+2');
  await app.key('End'); await picked('small.txt');
  await app.key('ArrowUp'); await picked('cat.txt');
  await app.key('Home'); await picked('other');
  await app.key('b'); await picked('big.txt');
  await app.key('Ctrl+1');
});

test('the details view sorts by size', async () => {
  const files = async () => (await app.names()).filter(n => /^(big|cat|small)/.test(n)).join();
  await app.key('Ctrl+2');
  await app.click('.lhead [data-arg="size"]');
  assert.equal(await files(), 'big.txt,cat.txt,small.txt');
  await app.click('.lhead [data-arg="size"]');
  assert.equal(await files(), 'small.txt,cat.txt,big.txt');
  await app.click('.lhead [data-arg="name"]');
  assert.equal(await files(), 'big.txt,cat.txt,small.txt');
  await app.key('Ctrl+1');
});

test('tabs keep their own folder', async () => {
  await app.key('Ctrl+T');
  await app.until(() => document.querySelectorAll('.tab').length === 2, 'two tabs');
  await app.goto(path.join(app.dir, 'other'));
  await app.see('in other.txt');
  await app.key('Ctrl+Tab');
  await app.see('cat.txt');
  await app.key('Ctrl+Tab');
  await app.see('in other.txt');
  await app.key('Ctrl+W');
  await app.see('cat.txt');
});

test('right-click shows what you can do with a file', async () => {
  await app.item('cat.txt', {button:'right'});
  await app.until(() => /Rename/.test(document.querySelector('.ctx')?.innerText) && /Copy/.test(document.querySelector('.ctx').innerText), 'a menu with Rename and Copy');
  await app.key('Escape');
  await app.until(() => !document.querySelector('.ctx'), 'the menu to close');
});

test('Files that only exist in the cloud aren’t opened until you ask', async () => {
  // Windows marks them "offline"; the mark is all Files has to go by.
  execFileSync('attrib', ['+O', path.join(app.dir, 'cat.txt')]);
  await app.key('F5');
  await app.until(() => document.querySelectorAll('#main .cloud-badge').length === 1, 'one cloud badge');
  await app.select('cat.txt');
  const said = () => document.querySelector('#preview').innerText;
  await app.until(() => document.querySelector('#preview').innerText.includes('only in the cloud'), 'the note in the inspector');
  assert.ok(await app.ev(() => !!document.querySelector('#preview [data-act="cloud-fetch"]')), 'a button to download it');
  assert.doesNotMatch(await app.ev(said), /^cat$/m, 'its text isn’t shown');
  await app.select('small.txt');
  await app.until(() => !document.querySelector('#preview').innerText.includes('cloud'), 'a normal file without the note');
});

test('tabs, folder and view are back after a restart', async () => {
  await app.key('Ctrl+2');
  await app.key('Ctrl+T');
  await app.goto(path.join(app.dir, 'sub'));
  await app.see('in sub.txt');
  await app.quit();
  await app.launch();
  const tabs = await app.ev(() => [...document.querySelectorAll('.tab')].map(t => t.title.split('\\').pop()));
  assert.ok(tabs.includes('sub') && tabs.includes('work'), `tabs: ${tabs}`);
  assert.ok(await app.ev(() => !!document.querySelector('#main .lhead')), 'still the details view');
  await app.key('Ctrl+1');
  // Files remembers the view of each folder, so the others go back to icons too.
  await app.goto(app.dir);
  await app.key('Ctrl+1');
});

const tabs = () => app.ev(() => [...document.querySelectorAll('.tab')].map(t => t.title.split('\\').pop()).join());
const details = () => app.ev(() => !!document.querySelector('#main .lhead'));

test('Ctrl+Shift+T opens closed tabs again, where they were and with their history', async () => {
  await app.key('Ctrl+T');
  await app.goto(path.join(app.dir, 'sub'));
  await app.goto(path.join(app.dir, 'sub', 'deep'));
  await app.key('Ctrl+T');
  await app.goto(path.join(app.dir, 'other'));
  assert.equal(await tabs(), 'work,deep,other');
  await app.click('.tab[title$="deep"]');
  await app.see('bottom.txt');
  await app.key('Ctrl+W');
  await app.until(() => document.querySelectorAll('.tab').length === 2, 'the tab to close');
  await app.see('in other.txt');
  await app.click('.tab[title$="work"]');
  await app.see('cat.txt');
  await app.key('Ctrl+W');
  await app.until(() => document.querySelectorAll('.tab').length === 1, 'the tab to close');
  await app.key('Ctrl+Shift+T');
  await app.see('cat.txt');
  assert.equal(await tabs(), 'work,other');
  await app.key('Ctrl+Shift+T');
  await app.see('bottom.txt');
  assert.equal(await tabs(), 'work,deep,other', 'back in its old place');
  await app.key('Alt+ArrowLeft');
  await app.see('in sub.txt');
});

test('each folder keeps the view you picked there', async () => {
  try {
    await app.goto(path.join(app.dir, 'sub'));
    await app.key('Ctrl+2');
    await app.until(() => !!document.querySelector('#main .lhead'), 'details');
    await app.goto(path.join(app.dir, 'other'));
    await app.see('in other.txt');
    assert.ok(await details(), 'a folder without its own view keeps the one the tab has');
    await app.key('Ctrl+1');
    await app.goto(path.join(app.dir, 'sub'));
    await app.see('in sub.txt');
    assert.ok(await details(), 'sub is in details again');
    await app.key('Alt+ArrowLeft');
    await app.see('in other.txt');
    assert.ok(!await details(), 'other is in icons again');
    // New tabs, and the folder after a restart.
    await app.key('Ctrl+T');
    await app.goto(path.join(app.dir, 'sub'));
    await app.see('in sub.txt');
    assert.ok(await details());
    await app.quit();
    await app.launch();
    await app.goto(app.dir);
    await app.goto(path.join(app.dir, 'sub'));
    await app.see('in sub.txt');
    assert.ok(await details(), 'remembered after a restart');
  } finally {
    await app.goto(path.join(app.dir, 'sub'));
    await app.key('Ctrl+1');
  }
});
