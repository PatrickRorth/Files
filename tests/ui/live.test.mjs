// The list follows what other programs do, without getting in the way of what you are doing.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, sleep } from './app.mjs';

let app;
const TREE = {'a.txt':'a', 'b.txt':'b', many:Object.fromEntries([...Array(300).keys()].map(i => [`file ${String(i).padStart(3, '0')}.txt`, 'x']))};
const at = (...p) => path.join(app.dir, ...p);
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

test('new, renamed and deleted files show by themselves', async () => {
  fs.writeFileSync(at('new.txt'), 'x');
  await app.see('new.txt');
  fs.renameSync(at('new.txt'), at('newer.txt'));
  await app.see('newer.txt'); await app.notSee('new.txt');
  fs.rmSync(at('newer.txt'));
  await app.notSee('newer.txt');
});

test('files keep showing while a program writes without a pause', async () => {
  let n = 0, seen = 0;
  const end = Date.now() + 4000;
  while (Date.now() < end && !seen) { fs.writeFileSync(at(`part ${n++}.txt`), 'x'); await sleep(50); seen = (await app.names()).filter(x => x.startsWith('part')).length; }
  assert.ok(seen, `nothing after ${n} new files`);
});

test('the size of a file a program has open keeps up', async () => {
  const f = fs.openSync(at('a.txt'), 'a');
  try {
    for (const [kb, shown] of [[200, '200 KB'], [300, '500 KB']]) {
      fs.writeSync(f, 'x'.repeat(kb * 1024));
      await app.until(t => [...document.querySelectorAll('#main .item')].find(e => e.dataset.key.endsWith('\\a.txt')).innerText.includes(t), `a.txt at ${shown}`, shown);
    }
  } finally { fs.closeSync(f); }
});

test('a change while you rename waits, and shows afterwards', async () => {
  await app.select('a.txt');
  await app.key('F2');
  await app.until(() => document.activeElement.id === 'renameIn', 'the name box');
  await app.type('half typed');
  await app.ev(() => { window.__box = document.querySelector('#renameIn'); });
  fs.writeFileSync(at('new.txt'), 'x');
  await sleep(1500); // long enough for it to have shown, had it not waited
  assert.ok(await app.ev(() => document.querySelector('#renameIn') === window.__box && window.__box.value === 'half typed'), 'the name box was disturbed');
  await app.key('Escape');
  await app.see('new.txt');
  assert.ok(fs.existsSync(at('a.txt')));
});

test('the list stays where you scrolled to', async () => {
  await app.goto(at('many'));
  await app.item('file 150.txt');
  const where = () => app.ev(() => Math.round(document.querySelector('#main').scrollTop));
  const y = await where();
  assert.ok(y > 100, 'scrolled down');
  fs.writeFileSync(at('many', 'zz new.txt'), 'x');
  await app.until(() => /301 items/.test(document.querySelector('#status').innerText), '301 items');
  assert.ok(Math.abs(await where() - y) < 5, 'the list jumped');
});
