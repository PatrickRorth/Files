// Deleting: the Recycle Bin, undo, and files that are open in a program.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, hold } from './app.mjs';

let app;
const TREE = {'a.txt':'a', 'b.txt':'b', 'open.txt':'open', project:{sub:{'plan.txt':'plan'}}};
const on = (...p) => fs.existsSync(path.join(app.dir, ...p));
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

test('Del moves to the Recycle Bin, and undo brings it back', async () => {
  await app.select('a.txt', 'b.txt');
  await app.key('Delete');
  await app.message('Moved 2 items to the Recycle Bin');
  await app.notSee('a.txt');
  assert.ok(!on('a.txt') && !on('b.txt') && on('open.txt'));
  await app.key('Ctrl+Z');
  await app.see('a.txt'); await app.see('b.txt');
  assert.equal(fs.readFileSync(path.join(app.dir, 'a.txt'), 'utf8'), 'a');
});

test('a file open in a program: says which, and never offers to delete it for good', async () => {
  const free = await hold(path.join(app.dir, 'open.txt'));
  try {
    await app.select('a.txt', 'open.txt');
    await app.key('Delete');
    const said = await app.dialog('is in use');
    assert.match(said, /Open in .*PowerShell/i);
    assert.doesNotMatch(said, /permanently/i);
    assert.ok(!on('a.txt') && on('open.txt'), 'the free file goes, the open one stays');
  } finally { await free(); }
  await app.click('#fdAgain');
  await app.notSee('open.txt');
  await app.noDialog();
  assert.ok(!on('open.txt'));
  await app.key('Ctrl+Z');
  await app.see('open.txt');
});

test('a folder with an open file in it names that file', async () => {
  const free = await hold(path.join(app.dir, 'project', 'sub', 'plan.txt'));
  try {
    await app.select('project');
    await app.key('Delete');
    assert.match(await app.dialog('is in use'), /plan\.txt.*PowerShell/is);
    assert.ok(on('project', 'sub', 'plan.txt'));
  } finally { await free(); }
});

test('something the Recycle Bin can’t take: asks before deleting for good', async () => {
  const odd = '\\\\?\\' + path.join(app.dir, 'dot.');
  fs.writeFileSync(odd, 'x');
  try {
    await app.select('dot.');
    await app.key('Delete');
    assert.match(await app.dialog('The Recycle Bin can’t take this'), /permanently/);
    await app.click('#mCancel');
    await app.noDialog();
    assert.ok(fs.existsSync(odd), 'Cancel keeps it');
  } finally { fs.rmSync(odd, {force:true}); }
});

test('Shift+Del asks first', async () => {
  await app.select('a.txt');
  await app.key('Shift+Delete');
  await app.dialog('Permanently delete “a.txt”?');
  await app.click('#mCancel');
  await app.noDialog();
  assert.ok(on('a.txt'));
  await app.key('Shift+Delete');
  await app.dialog('Permanently delete “a.txt”?');
  await app.click('#mOk');
  await app.notSee('a.txt');
  assert.ok(!on('a.txt'));
});
