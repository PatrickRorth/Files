// Updates, in Settings › About. Nothing here goes on the internet: the test answers for GitHub and for the installer.
import assert from 'node:assert/strict';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App, retry } from './app.mjs';

let app;
after(() => app?.stop());
// Started by the first test that runs, so picking tests by name doesn't leave a window open in the other files.
beforeEach(async () => { app ??= await App.start({}); await app.reset({}); });
afterEach(() => app?.check());

async function about() {
  await app.key('Ctrl+,');
  await app.click('[data-sec="about"]');
  await app.dialog('Where settings are kept');
}
const row = () => app.ev(() => [...document.querySelectorAll('.set-row')].find(r => r.querySelector('b')?.textContent === 'Updates')?.innerText.replace(/\s+/g, ' '));

test('a newer version: Install downloads it, after you click', async () => {
  app.answers.update_check = {ok:{version:'9.9.9', notes:'Faster'}};
  await about();
  await app.click('[data-upd="check"]');
  await app.until(() => /9\.9\.9 is ready/.test(document.querySelector('.settings').innerText), 'the new version');
  assert.ok(!app.asked.some(a => a.cmd === 'update_install'), 'nothing installed before the click');
  await app.click('[data-upd="install"]');
  await retry('the download to start', 5000, () => app.asked.some(a => a.cmd === 'update_install'));
});

test('this is the newest version', async () => {
  app.answers.update_check = {ok:null};
  await about();
  await app.click('[data-upd="check"]');
  await app.until(() => /is the newest version/.test(document.querySelector('.settings').innerText), 'the answer');
});

test('no internet: says so, and how to update without it', async () => {
  app.answers.update_check = {err:'error sending request for url (https://github.com/…)'};
  await about();
  await app.click('[data-upd="check"]');
  await app.until(() => /Couldn’t check for updates/.test(document.querySelector('.settings').innerText), 'the error');
  assert.match(await row(), /run a newer installer/);
  assert.ok(await app.ev(() => ![...document.querySelectorAll('.set-row b')].some(b => b.textContent === 'Without internet')), 'no separate row about it');
  assert.ok(await app.ev(() => !document.querySelector('[data-upd="file"]')), 'no installer to choose in the app');
});

const text = () => app.ev(() => document.querySelector('.settings').innerText.replace(/\s+/g, ' '));

test('this build: settings in app storage, and updates on', async () => {
  await about();
  assert.match(await text(), /Where settings are kept In this PC’s app storage/);
  assert.ok(await app.ev(() => !!document.querySelector('[data-upd="check"]') && !!document.querySelector('[data-toggle="autoUpdate"]')));
});

test('installed with Updates="0" and Settings="…": no checking, and the folder is shown', async () => {
  app.answers.install_info = {ok:{settings:'D:\\Settings\\ana\\Files', chosen:true, updates:false, adminUpdates:false}};
  await about();
  await app.until(() => /Turned off for this PC/.test(document.querySelector('.settings').innerText), 'updates turned off');
  assert.ok(await app.ev(() => !document.querySelector('[data-upd]') && !document.querySelector('[data-toggle="autoUpdate"]')), 'nothing to check or turn on');
  assert.match(await text(), /D:\\Settings\\ana\\Files, a hidden folder chosen when Files was installed/);
  assert.ok(!app.asked.some(a => a.cmd === 'update_check'));
});

test('installed for everyone, opened by someone who isn’t an administrator', async () => {
  app.answers.install_info = {ok:{settings:'', chosen:false, updates:true, adminUpdates:true}};
  await about();
  await app.until(() => /your administrator installs its updates/.test(document.querySelector('.settings').innerText), 'who updates');
  assert.ok(await app.ev(() => !document.querySelector('[data-upd]')));
});
