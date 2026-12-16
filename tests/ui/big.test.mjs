// A folder with 10,000 files: only the rows on screen are drawn, but everything can be reached.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, sleep } from './app.mjs';

let app;
const N = 10000, name = i => `file ${String(i).padStart(5, '0')}.txt`;
const TREE = {many:Object.fromEntries([...Array(N).keys()].map(i => [name(i), 'x'])), few:{'one.txt':'1'}};
const many = () => path.join(app.dir, 'many');
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

const drawn = () => app.ev(() => document.querySelectorAll('#main .item').length);
/** The names on screen, top to bottom. */
const onScreen = () => app.ev(() => { const b = document.querySelector('#main').getBoundingClientRect(); return [...document.querySelectorAll('#main .item')].filter(e => { const r = e.getBoundingClientRect(); return r.bottom > b.top + 40 && r.top < b.bottom; }).map(e => e.dataset.key.split('\\').pop()); });
const status = () => app.ev(() => document.querySelector('#status').innerText.replace(/\s+/g, ' '));
const frame = () => app.ev(() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r))));

for (const [view, key] of [['icons', 'Ctrl+1'], ['details', 'Ctrl+2']]) {
  test(`${view}: all 10,000 can be reached, but only a few hundred are drawn`, async () => {
    try {
      await app.goto(many());
      await app.key(key);
      await app.see(name(0));
      assert.match(await status(), /10.000 items/);
      assert.ok(await drawn() < 400, `drawn: ${await drawn()}`);
      assert.ok(await app.ev(() => !document.querySelector('[data-act="more"]')), 'no “Show all” button');
      // End goes to the last one, Home back to the first.
      await app.select(name(0));
      await app.key('End');
      await app.until(n => document.querySelector('#main .item.focus')?.dataset.key.endsWith(n), 'the last one to have focus', name(N - 1));
      assert.ok((await onScreen()).includes(name(N - 1)), 'and on screen');
      await app.key('Home');
      await app.until(n => document.querySelector('#main .item.focus')?.dataset.key.endsWith(n), 'the first one', name(0));
      // Dragging the scroll bar to the middle shows the middle.
      await app.ev(() => { const m = document.querySelector('#main'); m.scrollTop = (m.scrollHeight - m.clientHeight) / 2; });
      await frame();
      const mid = (await onScreen()).map(n => +n.slice(5, 10));
      assert.ok(mid.length > 3 && mid.every(i => i > 4000 && i < 6000), `middle: ${mid.slice(0, 3)}`);
      assert.ok(await drawn() < 400);
      // Rows follow one another without gaps or repeats.
      assert.ok(mid.every((v, i) => !i || v === mid[i - 1] + 1), `in order: ${mid.join()}`);
      // Ctrl+A takes all of them, also the ones not drawn.
      await app.key('Ctrl+a');
      await app.until(() => /10.000 selected/.test(document.querySelector('#status').innerText), 'all selected');
      await app.key('Escape');
    } finally { await app.key('Ctrl+1'); }
  });
}

test('arrow keys move past the rows that are drawn', async () => {
  await app.goto(many());
  await app.key('Ctrl+2');
  try {
    await app.select(name(0));
    for (let i = 0; i < 60; i++) await app.key('ArrowDown');
    await app.until(n => document.querySelector('#main .item.focus')?.dataset.key.endsWith(n), 'focus 60 rows down', name(60));
    assert.ok((await onScreen()).includes(name(60)));
    await app.key('Shift+End');
    await app.until(() => /9.940 selected/.test(document.querySelector('#status').innerText), 'the rest selected');
  } finally { await app.key('Ctrl+1'); }
});

test('rename in the middle of a big folder', async () => {
  await app.goto(many());
  await app.see(name(0));
  await app.ev(() => { const m = document.querySelector('#main'); m.scrollTop = (m.scrollHeight - m.clientHeight) / 2; });
  await frame();
  const pick = (await onScreen())[2];
  await app.select(pick);
  await app.key('F2');
  await app.until(() => document.activeElement.id === 'renameIn', 'the name box');
  // Scrolling while the name box is open doesn't take it away.
  await app.ev(() => { document.querySelector('#main').scrollTop += 300; });
  await frame();
  assert.ok(await app.ev(() => document.activeElement.id === 'renameIn'), 'still typing');
  await app.type('a new name.txt');
  await app.key('Enter');
  await app.until(() => !document.querySelector('#renameIn'), 'the name box to close');
  await retry(() => fs.existsSync(path.join(many(), 'a new name.txt')));
  assert.ok(!fs.existsSync(path.join(many(), pick)));
});

test('a new file while you look at the middle: the rows on screen stay put', async () => {
  await app.goto(many());
  await app.see(name(0));
  await app.ev(() => { const m = document.querySelector('#main'); m.scrollTop = (m.scrollHeight - m.clientHeight) / 2; });
  await frame();
  const before = (await onScreen())[0];
  fs.writeFileSync(path.join(many(), 'aaa first.txt'), 'new');
  await app.until(() => /10.001 items/.test(document.querySelector('#status').innerText), 'the new file to be counted');
  await frame();
  const now = await onScreen();
  assert.ok(Math.abs(+now[0].slice(5, 10) - +before.slice(5, 10)) <= 30, `was ${before}, now ${now[0]}`);
});

test('a small folder is drawn whole, as before', async () => {
  await app.goto(path.join(app.dir, 'few'));
  await app.see('one.txt');
  assert.equal(await drawn(), 1);
});

async function retry(ok) { for (let i = 0; i < 100; i++) { if (ok()) return; await sleep(100); } assert.fail('waited 10 s'); }
