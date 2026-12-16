// Search by name (results along the way, Stop, new searches) and inside files.
// What happens during a search is tried on the system drive, because the test folder is searched in no time.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, DRIVE } from './app.mjs';

let app;
const TREE = {'report one.txt':'the word zebra is in here', 'other.txt':'nothing', deep:{er:{'Report two.txt':'x', 'report three.md':'Zebra again'}}};
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => app?.check());

const running = () => app.until(() => !!document.querySelector('[data-act="name-stop"]'), 'a search that can be stopped');
const done = () => app.until(() => !document.querySelector('#notice .spin') && /Searched|Showing the first/.test(document.querySelector('#notice').innerText), 'the search to finish');
const found = async n => { await app.until(n => document.querySelectorAll('#main .item').length === n, `${n} results`, n); return (await app.names()).sort((a, b) => a.localeCompare(b, 'en')); };

test('finds names in all folders below, in any case and with several words', async () => {
  await app.search('REPORT');
  assert.deepEqual(await found(3), ['report one.txt', 'report three.md', 'Report two.txt']);
  await done();
  await app.search('two rep');
  assert.deepEqual(await found(1), ['Report two.txt']);
  await app.search('no such name');
  await app.until(() => document.querySelector('#main').innerText.includes('No matches'), '“No matches”');
  await app.key('Escape');
  await app.see('other.txt');
});

test('Stop ends the search and keeps what it found', async () => {
  await app.goto(DRIVE);
  await app.search('zqx no such name zqx');
  await running();
  assert.ok(!await app.ev(() => document.querySelector('#main').innerText.includes('No matches')), 'says “No matches” before it is done');
  await app.click('[data-act="name-stop"]');
  await app.notice('Stopped');
  await app.until(() => document.querySelector('#main').innerText.includes('Nothing found before'), 'that it was stopped early');
});

test('results show while it is still searching, and a new word drops the old ones', async () => {
  await app.goto(DRIVE);
  // On every Windows, in many folders, and too few to reach the limit: the first search would still be running.
  await app.search('32.dll');
  await app.until(() => { const l = [...document.querySelectorAll('#main .item')]; return l.length > 3 && l.every(e => /32\.dll/i.test(e.dataset.key.split('\\').pop())) && !!document.querySelector('[data-act="name-stop"]'); }, '…32.dll files during the search');
  await app.search('notepad');
  await app.until(() => document.querySelectorAll('#main .item').length > 0 && !!document.querySelector('[data-act="name-stop"]'), 'results for notepad during the search');
  do assert.deepEqual((await app.names()).filter(n => !/notepad/i.test(n)), []); while (await app.ev(() => !!document.querySelector('[data-act="name-stop"]')));
});

test('another tab doesn’t get the results', async () => {
  await app.key('Ctrl+T');
  await app.until(() => document.querySelectorAll('.tab').length === 2, 'two tabs');
  await app.goto(DRIVE);
  await app.search('notepad');
  await running();
  await app.key('Ctrl+Tab');
  await app.see('other.txt');
  for (let i = 0; i < 20; i++) assert.deepEqual(await app.names(), ['deep', 'other.txt', 'report one.txt']);
  await app.key('Ctrl+Tab');
  await app.until(() => [...document.querySelectorAll('#main .item')].some(e => /notepad/i.test(e.dataset.key)), 'the search again');
});

test('rename, delete and undo in the results', async () => {
  await app.search('report');
  await found(3); await done();
  await app.ev(() => document.querySelector('#main').focus());
  await app.select('Report two.txt');
  await app.key('F2');
  await app.until(() => document.activeElement.id === 'renameIn', 'the name box');
  await app.type('report 2.txt');
  await app.key('Enter');
  await app.see('report 2.txt'); await app.notSee('Report two.txt');
  assert.ok(fs.existsSync(path.join(app.dir, 'deep', 'er', 'report 2.txt')));
  await app.select('report one.txt');
  await app.key('Delete');
  await app.notSee('report one.txt');
  assert.deepEqual(await found(2), ['report 2.txt', 'report three.md'], 'the others stay');
  await app.key('Ctrl+Z');
  await app.see('report one.txt');
});

test('coming back to the window doesn’t search again', async () => {
  await app.goto(DRIVE);
  await app.search('notepad');
  await done();
  await app.ev(() => { window.__row = document.querySelector('#main .item'); window.dispatchEvent(new Event('focus')); });
  for (let i = 0; i < 20; i++) assert.ok(!await app.ev(() => !!document.querySelector('[data-act="name-stop"]')), 'it searches again');
  assert.ok(await app.ev(() => window.__row.isConnected), 'the list was drawn again');
  await app.key('F5');
  await running();
});

test('search inside files finds the line, and leaves cloud files alone', async () => {
  execFileSync('attrib', ['+O', path.join(app.dir, 'deep', 'er', 'report three.md')]);
  await app.key('Ctrl+2'); // the details view shows the line
  await app.key('Ctrl+Shift+F');
  try {
    await app.type('zebra');
    await app.key('Enter');
    await app.see('report one.txt');
    await app.notice('1 file only in the cloud wasn’t searched');
    assert.match(await app.text('report one.txt'), /the word zebra is in here/);
    assert.equal((await app.names()).length, 1);
  } finally { await app.click('#sGrep'); }
});
