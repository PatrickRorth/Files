// Deleting: the Recycle Bin, undo, and files that are open in a program.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, hold, retry } from './app.mjs';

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

/* ---------- drives without a Recycle Bin (network, USB sticks): `nobin` stands in for one ---------- */
const NET = {...TREE, nobin:{'plan.txt':'new', 'other.txt':'other', docs:{'in.txt':'now'}}, 'plan.txt':'from here'};
const net = async () => { await app.reset(NET); await app.goto(path.join(app.dir, 'nobin')); };

test('no Recycle Bin: Del asks before deleting for good', async () => {
  await net();
  await app.select('plan.txt');
  await app.key('Delete');
  const said = await app.dialog('The Recycle Bin can’t take this');
  assert.match(said, /no Recycle Bin on this drive/);
  assert.match(said, /permanently.*can’t be undone/is);
  await app.click('#mCancel');
  await app.noDialog();
  assert.ok(on('nobin', 'plan.txt'), 'Cancel keeps it');
  await app.key('Delete');
  await app.dialog('The Recycle Bin can’t take this');
  await app.click('#mOk');
  await app.notSee('plan.txt');
  assert.ok(!on('nobin', 'plan.txt') && on('nobin', 'other.txt'));
});

test('no Recycle Bin: undoing a new folder doesn’t delete it for good', async () => {
  await net();
  await app.key('Ctrl+Shift+N');
  await app.until(() => document.activeElement.matches('#main input, #main textarea'), 'the name box');
  await app.key('Enter');
  await app.see('New folder');
  await app.key('Ctrl+Z');
  await app.message('no Recycle Bin on this drive');
  assert.ok(on('nobin', 'New folder'));
});

test('no Recycle Bin: Replace says the old one is gone for good', async () => {
  await net();
  await app.goto(app.dir);
  await app.select('plan.txt');
  await app.key('Ctrl+C');
  await app.goto(path.join(app.dir, 'nobin'));
  await app.key('Ctrl+V');
  await app.dialog('The normal way');
  await app.click('[data-cm="normal"]');
  await app.until(() => !document.querySelector('#qconf').hidden && /deletes the old one for good/.test(document.querySelector('#qconf').innerText), 'the warning');
  await app.click('#qconf button', {text:'Replace'});
  await retry('the new file', 5000, () => fs.readFileSync(path.join(app.dir, 'nobin', 'plan.txt'), 'utf8') === 'from here');
});

test('no Recycle Bin: Restore keeps the current file under another name', async () => {
  const old = path.join(app.home, 'snaps', '@GMT-2026.12.01-10.00.00');
  fs.mkdirSync(path.join(old, 'docs'), {recursive:true});
  fs.writeFileSync(path.join(old, 'plan.txt'), 'old version'); fs.writeFileSync(path.join(old, 'docs', 'in.txt'), 'old in');
  for (const [name, file, was, now] of [['plan.txt', '', 'old version', 'new'], ['docs', 'in.txt', 'old in', 'now']]) {
    await net();
    await app.item(name, {button:'right'});
    await app.click('.ctx .mi', {text:'Previous versions'});
    await app.dialog('Previous versions of');
    await app.click('#vRestore');
    assert.match(await app.dialog('Restore “'), /no Recycle Bin on this drive, so the current one stays.*before restore/s);
    await app.click('#mOk');
    const dir = path.join(app.dir, 'nobin');
    await retry('the old version', 5000, () => on('nobin', name) && fs.readFileSync(path.join(dir, name, file), 'utf8') === was);
    const kept = fs.readdirSync(dir).filter(n => n.includes('(before restore '));
    assert.equal(kept.length, 1);
    assert.equal(fs.readFileSync(path.join(dir, kept[0], file), 'utf8'), now);
  }
});
