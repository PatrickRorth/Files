// Tabs with a saved identity: the tools run in that identity's helper process (started like `runas /netonly`).
// The identity is made up; Windows checks its password only on the network, so local files work and show that the
// helper answers, sends progress and hits, starts PowerShell and keeps a size map between calls.
// The list of identities is in FILES_TEST_IDENTITIES_FILE; its password goes in Credential Manager and is removed after.
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import path from 'node:path';
import { after, test } from 'node:test';
import { App } from './app.mjs';

let app, id;
after(async () => {
  if (app && id) await app.ev(i => window.__TAURI__.core.invoke('identity_remove', {id:i}), id).catch(() => {});
  await app?.stop();
});

test('tools run as a saved identity', async () => {
  app = await App.start({'a.txt':'hello needle', sub:{'b.txt':'needle again'}});
  id = (await app.ev(() => window.__TAURI__.core.invoke('identity_save', {id:null, name:'Test helper', domain:'', user:'files-test-nobody', password:'x', color:'blue'}))).id;
  const as = (cmd, args) => app.ev((i, c, a) => window.__TAURI__.core.invoke('tool_as', {identity:i, cmd:c, args:a}), id, cmd, args);

  const h = await as('tool_hash', {path:path.join(app.dir, 'a.txt'), algos:['sha256'], job:9001});
  assert.equal(h.sha256, crypto.createHash('sha256').update('hello needle').digest('hex'));

  // Hits and progress come back as events, like in a normal tab.
  const hits = await app.ev(async (i, root) => {
    const got = [];
    const stop = await window.__TAURI__.event.listen('grep-hits', e => { if (e.payload.job === 9002) got.push(...e.payload.hits); });
    const options = {root, query:'needle', caseSensitive:false, kind:'', minSize:0, maxSize:0, modifiedAfter:0, showHidden:false, includeCloud:false};
    await window.__TAURI__.core.invoke('tool_as', {identity:i, cmd:'grep_search', args:{options, job:9002}});
    await new Promise(r => setTimeout(r, 300));
    stop();
    return got.length;
  }, id, app.dir);
  assert.ok(hits >= 2, `hits: ${hits}`);

  // PowerShell, started by the helper.
  const acl = await as('tool_acl', {path:app.dir});
  assert.ok(acl.owner, JSON.stringify(acl));

  // The size map stays in the helper between calls.
  const sum = await as('tool_sizemap_scan', {path:app.dir, job:9003});
  assert.equal(sum.files, 2);
  assert.equal((await as('tool_sizemap_top', {job:9003})).length, 2);
  await as('tool_sizemap_close', {job:9003});

  // File listing through the same helper still works while it does tools.
  const list = await app.ev((i, p) => window.__TAURI__.core.invoke('list_dir', {path:p, identity:i}), id, app.dir);
  assert.deepEqual(list.map(e => e.name).sort(), ['a.txt', 'sub']);
  app.check();
});
