// Changing things: new folders, renaming, copying, moving, and undoing it all.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, hold } from './app.mjs';

let app;
const TREE = {'a.txt':'from a', 'b.txt':'b', sub:{'b.txt':'another b'}};
const on = (...p) => fs.existsSync(path.join(app.dir, ...p)), read = (...p) => fs.readFileSync(path.join(app.dir, ...p), 'utf8');
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

const boxOpen = () => app.until(() => document.activeElement.id === 'renameIn', 'the name box');
/** Split view with the folder on the left and `sub` on the right; the left one is active. */
async function split() {
  await app.key('Ctrl+Shift+S');
  await app.until(() => !document.querySelector('#slot1').hidden && !!document.querySelector('#slot1 .snap .item'), 'two panes');
  await app.key('F6');
  await app.until(() => document.querySelector('#slot1').classList.contains('on'), 'the right pane active');
  await app.goto(path.join(app.dir, 'sub'));
  await app.key('F6');
  await app.until(() => document.querySelector('#slot0').classList.contains('on'), 'the left pane active');
  await app.see('a.txt');
}
/** Files asks how to copy: the normal way. */
const normally = async () => { await app.dialog('The normal way'); await app.click('[data-cm="normal"]'); };

test('a new folder gets the name you type, and undo removes it', async () => {
  await app.key('Ctrl+Shift+N');
  await boxOpen();
  await app.type('My folder');
  await app.key('Enter');
  await app.see('My folder');
  assert.ok(on('My folder') && !on('New folder'));
  await app.key('Ctrl+Z');
  await app.notSee('My folder');
  await app.key('Ctrl+Z');
  await app.notSee('New folder');
  assert.ok(!on('My folder') && !on('New folder'));
});

test('rename, undo and redo', async () => {
  await app.select('a.txt');
  await app.key('F2');
  await boxOpen();
  await app.type('renamed.txt');
  await app.key('Enter');
  await app.see('renamed.txt');
  assert.ok(on('renamed.txt') && !on('a.txt'));
  await app.key('Ctrl+Z');
  await app.see('a.txt');
  assert.ok(on('a.txt') && !on('renamed.txt'));
  await app.key('Ctrl+Y');
  await app.see('renamed.txt');
  assert.equal(read('renamed.txt'), 'from a');
});

test('Esc leaves the name alone, and so does a name Windows can’t have', async () => {
  await app.select('a.txt');
  await app.key('F2');
  await boxOpen();
  await app.type('no.txt');
  await app.key('Escape');
  await app.until(() => !document.querySelector('#renameIn'), 'the name box to close');
  assert.ok(on('a.txt') && !on('no.txt'));
  await app.key('F2');
  await boxOpen();
  await app.type('what?.txt');
  await app.key('Enter');
  await app.message('can\'t contain');
  assert.ok(on('a.txt'));
});

test('a name that is taken doesn’t replace the other file', async () => {
  await app.select('a.txt');
  await app.key('F2');
  await boxOpen();
  await app.type('b.txt');
  await app.key('Enter');
  await app.message('already');
  assert.equal(read('a.txt'), 'from a');
  assert.equal(read('b.txt'), 'b');
});

test('duplicate makes a copy next to the file', async () => {
  await app.select('a.txt');
  await app.key('Ctrl+D');
  await app.see('a - Copy.txt');
  assert.equal(read('a - Copy.txt'), 'from a');
});

test('copy to the other pane, and undo', async () => {
  await split();
  await app.select('a.txt');
  await app.key('F7');
  await normally();
  await app.until(() => /a\.txt/.test(document.querySelector('#slot1 .snap').innerText), 'a.txt in the other pane');
  assert.equal(read('sub', 'a.txt'), 'from a');
  assert.ok(on('a.txt'), 'the original stays');
  await app.key('Ctrl+Z');
  await app.until(() => !/a\.txt/.test(document.querySelector('#slot1 .snap').innerText), 'the copy to go again');
  assert.ok(on('a.txt') && !on('sub', 'a.txt'));
});

test('move to the other pane, and undo', async () => {
  await split();
  await app.select('a.txt');
  await app.key('F8');
  await normally();
  await app.notSee('a.txt');
  assert.ok(!on('a.txt') && on('sub', 'a.txt'));
  await app.key('Ctrl+Z');
  await app.see('a.txt');
  assert.ok(on('a.txt') && !on('sub', 'a.txt'));
});

test('a file with the same name in the way: nothing is replaced without asking', async () => {
  await split();
  await app.select('b.txt');
  await app.key('F7');
  await normally();
  await app.until(() => !document.querySelector('#qconf').hidden && /b\.txt/.test(document.querySelector('#qconf').innerText), 'the question about b.txt');
  assert.equal(read('sub', 'b.txt'), 'another b');
  await app.click('#qconf button', {text:'Keep both'});
  await app.until(() => document.querySelectorAll('#slot1 .snap .item').length === 2, 'both files');
  assert.equal(read('sub', 'b.txt'), 'another b');
  assert.equal(fs.readdirSync(path.join(app.dir, 'sub')).length, 2);
});

const card = re => app.until((s, f) => !document.querySelector('#qpanel').hidden && new RegExp(s, f).test(document.querySelector('#qpanel').innerText), `${re} in the copy panel`, re.source, re.flags);
const again = () => app.click('#qpanel [data-qact="again"]');
const PROJECT = {...TREE, project:{'one.txt':'1', deep:{'plan.txt':'plan'}}};

test('copying a file that is open: says which program, and tries again', async () => {
  await split();
  const free = await hold(path.join(app.dir, 'a.txt'));
  try {
    await app.select('a.txt');
    await app.key('F7');
    await normally();
    await card(/“a\.txt” is open in .*PowerShell/i);
    await card(/Couldn’t copy “a\.txt”/);
    assert.ok(!on('sub', 'a.txt'));
    await app.click('#qpanel [data-qact="who"]');
    await app.dialog('PowerShell');
    await app.key('Escape');
    await app.noDialog();
  } finally { await free(); }
  await again();
  await app.until(() => /a\.txt/.test(document.querySelector('#slot1 .snap').innerText), 'a.txt in the other pane');
  assert.equal(read('sub', 'a.txt'), 'from a');
});

test('moving a folder with an open file in it: that file stays whole, the rest follows later, and undo takes it all back', async () => {
  await app.reset(PROJECT);
  await split();
  const free = await hold(path.join(app.dir, 'project', 'deep', 'plan.txt'), 'Read');
  try {
    await app.select('project');
    await app.key('F8');
    await normally();
    await card(/“plan\.txt” is open in .*PowerShell/i);
    assert.ok(on('sub', 'project', 'one.txt') && !on('project', 'one.txt'));
    assert.ok(on('project', 'deep', 'plan.txt') && !on('sub', 'project', 'deep', 'plan.txt'), 'one plan.txt, not two');
  } finally { await free(); }
  await again();
  await app.notSee('project');
  assert.equal(read('sub', 'project', 'deep', 'plan.txt'), 'plan');
  assert.ok(!on('project'), 'no empty folders left behind');
  await app.key('Ctrl+Z');
  await app.see('project');
  assert.ok(read('project', 'deep', 'plan.txt') === 'plan' && on('project', 'one.txt') && !on('sub', 'project'));
});

test('undoing a move that is only half done is refused, and nothing is lost', async () => {
  await app.reset(PROJECT);
  await split();
  const free = await hold(path.join(app.dir, 'project', 'deep', 'plan.txt'), 'Read');
  try {
    await app.select('project');
    await app.key('F8');
    await normally();
    await card(/“plan\.txt” is open/);
    await app.key('Ctrl+Z');
    await app.message('already an item');
    assert.ok(read('project', 'deep', 'plan.txt') === 'plan' && on('sub', 'project', 'one.txt'));
  } finally { await free(); }
});

test('copying a folder again only takes the file that was open, without questions', async () => {
  await app.reset(PROJECT);
  await split();
  const free = await hold(path.join(app.dir, 'project', 'deep', 'plan.txt'));
  try {
    await app.select('project');
    await app.key('F7');
    await normally();
    await card(/“plan\.txt” is open in .*PowerShell/i);
    fs.writeFileSync(path.join(app.dir, 'sub', 'project', 'one.txt'), 'changed since');
  } finally { await free(); }
  await again();
  await app.message('Copied “plan.txt”');
  assert.ok(await app.ev(() => document.querySelector('#qconf').hidden), 'no question');
  assert.equal(read('sub', 'project', 'deep', 'plan.txt'), 'plan');
  assert.equal(read('sub', 'project', 'one.txt'), 'changed since');
});

test('replacing a file that is open: the old one stays, and the answer is remembered', async () => {
  await split();
  const free = await hold(path.join(app.dir, 'sub', 'b.txt'), 'Read');
  try {
    await app.select('b.txt');
    await app.key('F7');
    await normally();
    await app.until(() => !document.querySelector('#qconf').hidden, 'the question');
    await app.click('[data-qc="replace"]');
    await card(/“b\.txt” is open in .*PowerShell/i);
    assert.equal(read('sub', 'b.txt'), 'another b');
  } finally { await free(); }
  await again();
  await app.message('Copied “b.txt”');
  assert.equal(read('sub', 'b.txt'), 'b');
  await app.key('Ctrl+Z');
  await app.message('Undone');
  assert.equal(read('sub', 'b.txt'), 'another b');
});
