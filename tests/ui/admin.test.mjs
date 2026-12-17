// Things that need administrator rights: Files' own sign-in window, then the work. Nothing runs as administrator in
// a test (Windows' prompt): app.mjs answers admin_files, versions_admin, open_terminal_admin and queue_admin itself.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { after, afterEach, beforeEach, test } from 'node:test';
import { App } from './app.mjs';

let app;
const TREE = {locked:{'x.txt':'x'}, 'free.txt':'free'};
const me = () => `${process.env.USERDOMAIN}\\${process.env.USERNAME}`;
// `locked` refuses you new items and deleting or renaming what is in it; x.txt refuses being deleted.
const icacls = (...a) => execFileSync('icacls', a, {stdio:'ignore'});
const lock = () => { icacls(path.join(app.dir, 'locked'), '/deny', `${me()}:(AD,WD,DC)`); icacls(path.join(app.dir, 'locked', 'x.txt'), '/deny', `${me()}:(D)`); };
const unlock = () => { for (const p of [path.join(app.dir, 'locked', 'x.txt'), path.join(app.dir, 'locked')]) try { icacls(p, '/remove:d', me()); } catch {} };
after(() => app?.stop());
beforeEach(async () => { app ??= await App.start(TREE); await app.reset(TREE); });
afterEach(() => { unlock(); return app?.check(); });

const signIn = () => app.until(() => !document.querySelector('#admin').hidden && !!document.querySelector('#adWho'), 'the sign-in window');
/** Signs in with the first account offered (yours, when you are an administrator), and sends it. */
async function signInFirst() {
  await signIn();
  const v = await app.ev(() => { const s = document.querySelector('#adWho'); s.value = s.options[0].value; s.dispatchEvent(new Event('change')); return s.value; });
  if (v === 'other') { await app.click('#adUser'); await app.type('PC\\admin'); await app.click('#adPass'); await app.type('x'); }
  await app.key('Enter');
}
const adminCalls = cmd => app.asked.filter(a => a.cmd === cmd).map(a => a.args);

test('renaming something Windows refuses: sign in, then it is done as administrator', async () => {
  lock();
  await app.goto(path.join(app.dir, 'locked'));
  await app.item('x.txt');
  await app.key('F2');
  await app.until(() => document.activeElement.id === 'renameIn', 'the name box');
  await app.type('y.txt');
  await app.key('Enter');
  await signIn();
  assert.match(await app.ev(() => document.querySelector('#admin').innerText), /Windows doesn’t let you rename “x\.txt”/);
  const who = await app.ev(() => [...document.querySelectorAll('#adWho option')].map(o => o.textContent));
  assert.equal(who.at(-1), 'Another account…');
  // Another account: wrong password first. The window stays, says why, and empties the password.
  await app.ev(() => { const s = document.querySelector('#adWho'); s.value = 'other'; s.dispatchEvent(new Event('change')); });
  await app.until(() => !document.querySelector('#adOther').hidden, 'the user name and password');
  app.answers.admin_files = {err:'SIGNIN: The user name or password is wrong.'};
  await app.click('#adUser'); await app.type('PC\\admin');
  await app.click('#adPass'); await app.type('not-it');
  await app.key('Enter');
  await app.until(() => /password is wrong/.test(document.querySelector('#adErr')?.innerText) && document.querySelector('#adPass').value === '', 'the error');
  app.answers.admin_files = {ok:null};
  await app.click('#adPass'); await app.type('right');
  await app.key('Enter');
  await app.until(() => document.querySelector('#admin').hidden, 'the window to close');
  const [, ok] = adminCalls('admin_files');
  assert.deepEqual(ok, {ops:[{op:'rename', path:path.join(app.dir, 'locked', 'x.txt'), to:'y.txt'}], auth:{kind:'other', user:'PC\\admin', password:'right'}});
  assert.equal(await app.ev(() => document.querySelector('#admin').innerHTML), '', 'nothing of the password is left in the page');
});

test('a new folder where Windows refuses you, and Cancel', async () => {
  lock();
  await app.goto(path.join(app.dir, 'locked'));
  await app.key('Ctrl+Shift+N');
  await signIn();
  assert.match(await app.ev(() => document.querySelector('#admin').innerText), /create a folder in locked/);
  await app.click('#adCancel');
  await app.until(() => document.querySelector('#admin').hidden, 'the window to close');
  assert.deepEqual(adminCalls('admin_files'), [], 'nothing done');
  await app.key('Ctrl+Shift+N');
  await signInFirst();
  await app.until(() => document.querySelector('#admin').hidden, 'the window to close');
  assert.deepEqual(adminCalls('admin_files')[0].ops, [{op:'newFolder', path:path.join(app.dir, 'locked', 'New folder')}]);
});

test('deleting what Windows refuses: asks, then deletes for good as administrator', async () => {
  lock();
  await app.goto(path.join(app.dir, 'locked'));
  await app.select('x.txt');
  await app.key('Delete');
  assert.match(await app.dialog('Windows refused to delete “x.txt”'), /won’t go to the Recycle Bin.*can’t be undone/s);
  await app.click('#mOk');
  await signInFirst();
  await app.until(() => document.querySelector('#admin').hidden, 'the window to close');
  assert.deepEqual(adminCalls('admin_files')[0].ops, [{op:'delete', path:path.join(app.dir, 'locked', 'x.txt')}]);
});

test('terminal and restore points as administrator go through the sign-in window', async () => {
  await app.item('locked', {button:'right'});
  await app.click('.ctx .mi', {text:'Open Terminal as administrator'});
  await signInFirst();
  await app.until(() => document.querySelector('#admin').hidden, 'the window to close');
  assert.equal(adminCalls('open_terminal_admin')[0].path, path.join(app.dir, 'locked'));
  // Windows said No: a quiet message, nothing else.
  await app.item('free.txt', {button:'right'});
  await app.until(() => /Previous versions/.test(document.querySelector('.ctx')?.innerText) && !document.querySelector('.ctx .mload'), 'the whole menu');
  await app.click('.ctx .mi', {text:'Previous versions'});
  await app.dialog('Previous versions of');
  await app.click('#vAdv');
  await app.click('#vRescan');
  await signInFirst();
  await app.message('test');
  assert.ok(await app.ev(() => document.querySelector('#admin').hidden));
  assert.equal(adminCalls('versions_admin')[0].action, 'scan');
});

test('a copy Windows refuses: the copy panel offers it as administrator', async () => {
  lock();
  await app.select('free.txt');
  await app.key('Ctrl+C');
  await app.goto(path.join(app.dir, 'locked'));
  await app.key('Ctrl+V');
  await app.dialog('The normal way');
  await app.click('[data-cm="normal"]');
  await app.until(() => /Copy it as administrator/.test(document.querySelector('#qpanel').innerText), 'the button');
  await app.click('#qpanel [data-qact="admin"]');
  await signInFirst();
  await app.message('Copied 1 item as administrator');
  assert.equal(adminCalls('queue_admin').length, 1);
});
