// Drives the real Files app for the window tests: starts files.exe with its own profile, presses real keys, clicks
// with a real mouse (through WebView2's debugging port) and reads what is on screen. Needs nothing but Node.
//
// Rules for tests, because they run on someone's own PC:
// - Work only inside `app.dir`, a throwaway folder. Searching C:\ is fine: it only reads names.
// - Don't press Ctrl+C or Ctrl+X (that replaces what is on the clipboard); copy with F7 in a split view.
// - Opening a file only notes it in `app.opened`; no program starts. Don't empty the Recycle Bin.
// - Wait for something to show with `until`, never for a fixed time.

import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '../..');
export const sleep = ms => new Promise(r => setTimeout(r, ms));
export const DRIVE = (process.env.SystemDrive || 'C:') + '\\';

/** The built app: FILES_EXE, or the release build. Refuses one that is older than the code. */
let built = null;
function exe() {
  if (built) return built;
  const meta = () => JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], {cwd:ROOT, maxBuffer:1 << 26}));
  const file = process.env.FILES_EXE || path.join(meta().target_directory, 'release', 'files.exe');
  assert.ok(fs.existsSync(file), `${file} isn't there. Run: cargo build --release`);
  const newest = p => fs.statSync(p).isDirectory() ? Math.max(0, ...fs.readdirSync(p).map(n => newest(path.join(p, n)))) : fs.statSync(p).mtimeMs;
  const parts = ['src', 'Cargo.toml', 'tauri.conf.json', 'build.rs', ...(process.env.FILES_UI ? [] : ['ui'])];
  const late = parts.filter(p => newest(path.join(ROOT, p)) > fs.statSync(file).mtimeMs);
  assert.ok(process.env.FILES_EXE || !late.length, `${late.join(', ')} changed after files.exe was built. Run: cargo build --release`);
  return built = file;
}

/** Makes files and folders: {'a.txt':'text', folder:{'b.txt':'x'}}. */
export function make(dir, tree) {
  fs.mkdirSync(dir, {recursive:true});
  for (const [name, v] of Object.entries(tree)) {
    if (typeof v === 'object' && !Buffer.isBuffer(v)) make(path.join(dir, name), v);
    else fs.writeFileSync(path.join(dir, name), v);
  }
}

/** Opens a file in another program (PowerShell) so nobody else can touch it; with share 'Read' others may read it but
 * not move it, like most programs. Returns a function that closes it. */
export async function hold(file, share = 'None') {
  const p = spawn('powershell', ['-NoProfile', '-Command', `$f = [IO.File]::Open('${file.replaceAll("'", "''")}', 'Open', 'ReadWrite', '${share}'); 'held'; Start-Sleep 120`], {windowsHide:true});
  await new Promise((ok, no) => { p.stdout.once('data', ok); p.once('exit', () => no(new Error(`PowerShell couldn't open ${file}`))); });
  return () => new Promise(r => { p.once('exit', r); p.kill(); });
}

/** Deletes a folder that a program may still be letting go of. */
async function remove(dir) {
  for (let i = 0; ; i++) {
    try { fs.rmSync(dir, {recursive:true, force:true}); return; } catch (e) { if (i >= 100) throw e; await sleep(100); }
  }
}

export async function retry(what, ms, fn) {
  const end = Date.now() + ms;
  for (;;) {
    const v = await fn();
    if (v) return v;
    if (Date.now() > end) throw new Error(`Waited ${ms / 1000} s for ${typeof what === 'function' ? await what() : what}`);
    await sleep(30);
  }
}

const KEYS = {Enter:13, Escape:27, Delete:46, Backspace:8, Tab:9, Home:36, End:35, ArrowLeft:37, ArrowUp:38, ArrowRight:39, ArrowDown:40, ',':188};
/** Commands that start another program. */
const OPENERS = ['open_path', 'open_copy', 'open_with', 'open_terminal', 'open_in_explorer', 'tool_end_process'];
/** Commands that go on the internet, install something or show a Windows dialog. Tests set the answer in `app.answers`.
 *  {pass:true}: the app answers, unless the test set an answer. */
const STUBS = {update_check:{err:'No internet during tests.'}, update_install:{ok:null}, install_info:{pass:true},
  // Administrator: never for real in a test (Windows' prompt). admin_info answers for real; it only reads.
  admin_info:{pass:true}, tool_as:{pass:true}, admin_files:{ok:null}, versions_admin:{err:'CANCELLED: test'}, open_terminal_admin:{ok:true}, queue_admin:{ok:1},
  // A remote desktop would put a real window on the screen. The saved list is real, in FILES_TEST_RDP_FILE.
  rdp_open:{ok:null}, rdp_place:{ok:null}, rdp_close:{ok:null}, rdp_focus:{ok:null}, rdp_disconnect:{ok:null}};
const MODS = {Alt:1, Ctrl:2, Shift:8};

export class App {
  /** Starts Files in a new throwaway folder filled with `tree`. */
  static async start(tree = {}) {
    const app = new App();
    app.home = fs.mkdtempSync(path.join(fs.realpathSync.native(os.tmpdir()), 'files-ui-'));
    app.dir = path.join(app.home, 'work');
    make(app.dir, tree);
    try { await app.launch(); await app.goto(app.dir); } catch (e) { if (app.proc) { app.proc.kill(); await app.gone; } await remove(app.home).catch(() => {}); throw e; }
    return app;
  }

  async launch() {
    const profile = path.join(this.home, 'profile'), port = path.join(profile, 'EBWebView', 'DevToolsActivePort');
    fs.rmSync(port, {force:true});
    this.problems = []; this.opened = []; this.asked = []; this.answers = {};
    // --new-window: otherwise an open Files would take over the request, and this one would quit.
    this.proc = spawn(exe(), ['--new-window', this.dir], {stdio:'ignore', env:{...process.env, WEBVIEW2_USER_DATA_FOLDER:profile, FILES_TEST_NOTES_DIR:path.join(this.home, 'notes'), FILES_TEST_RDP_FILE:path.join(this.home, 'rdp.json'),
      FILES_TEST_IDENTITIES_FILE:path.join(this.home, 'identities.json'),
      // `nobin` behaves like a network drive: no Recycle Bin, and the server keeps the previous versions in `snaps`.
      FILES_TEST_NO_BIN:path.join(this.dir, 'nobin'), FILES_TEST_SNAPSHOTS:`${path.join(this.dir, 'nobin')}|${path.join(this.home, 'snaps')}`,
      // The window may be behind others; it has to keep drawing.
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS:'--remote-debugging-port=0 --disable-features=CalculateNativeWinOcclusion --disable-backgrounding-occluded-windows --disable-renderer-backgrounding'}});
    this.gone = new Promise(r => this.proc.once('exit', r));
    const page = await retry('Files to start', 30000, async () => {
      try {
        const [p] = fs.readFileSync(port, 'utf8').split('\n');
        return (await (await fetch(`http://127.0.0.1:${p}/json`)).json()).find(t => t.type === 'page' && /tauri/.test(t.url));
      } catch { return null; }
    });
    this.ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((ok, no) => { this.ws.onopen = ok; this.ws.onerror = no; });
    this.calls = new Map(); this.last = 0;
    this.ws.onmessage = m => this.#heard(JSON.parse(m.data));
    this.ws.onclose = () => { for (const c of this.calls.values()) c.no(new Error('Files closed or crashed')); this.calls.clear(); };
    await this.send('Runtime.enable');
    await this.send('Emulation.setFocusEmulationEnabled', {enabled:true});
    const loaded = () => this.ev(() => !window.__old && document.readyState === 'complete' && !!document.querySelector('#status') && !!window.__TAURI__).catch(() => false);
    await retry('the page', 15000, loaded);
    // Files never really opens anything during a test: a program would pop up on the screen. The request is answered
    // here, outside the window (see #paused). With FILES_UI, so is the page: a changed ui/index.html without building.
    await this.send('Fetch.enable', {patterns:[...[...OPENERS, ...Object.keys(STUBS)].map(c => ({urlPattern:`*://ipc.localhost/${c}*`})), ...(process.env.FILES_UI ? [{urlPattern:'*://tauri.localhost/*', resourceType:'Document'}] : [])]});
    if (process.env.FILES_UI) {
      await this.ev(() => { window.__old = true; });
      await this.send('Page.reload');
      await retry('the changed page', 15000, loaded);
    }
    // The last thing Files does when it starts is putting the cursor in the list.
    await this.until(() => document.activeElement === document.querySelector('#main') && !/Loading/.test(document.querySelector('#status').innerText), 'the first folder');
    // WebView2 drops keys until it has drawn the window once, so press one that does nothing until it arrives.
    await this.ev(() => document.addEventListener('keydown', e => { if (e.key === 'F13') window.__ready = true; }, true));
    await retry('the keyboard to work', 15000, async () => { await this.key('F13'); return this.ev(() => !!window.__ready); });
  }

  #heard(m) {
    if (m.method === 'Runtime.exceptionThrown') { const d = m.params.exceptionDetails; this.problems.push((d.exception && (d.exception.description || d.exception.value)) || d.text); }
    if (m.method === 'Fetch.requestPaused') this.#paused(m.params);
    const c = this.calls.get(m.id); if (!c) return;
    this.calls.delete(m.id);
    if (m.error) c.no(new Error(m.error.message)); else c.ok(m.result);
  }
  #paused({requestId, request}) {
    const answer = (type, body, more = []) => this.send('Fetch.fulfillRequest', {requestId, responseCode:200, responseHeaders:[{name:'Content-Type', value:type}, ...more], body:Buffer.from(body).toString('base64')}).catch(() => {});
    if (!request.url.includes('//ipc.')) return answer('text/html', fs.readFileSync(process.env.FILES_UI));
    const cmd = new URL(request.url).pathname.slice(1), args = request.postData ? JSON.parse(request.postData) : {};
    const headers = how => [['Access-Control-Allow-Origin', '*'], ['Access-Control-Allow-Headers', '*'], ['Access-Control-Expose-Headers', '*'], ['Tauri-Response', how]].map(([name, value]) => ({name, value}));
    if (request.method !== 'POST') return answer('application/json', 'null', headers('ok'));
    if (OPENERS.includes(cmd)) { this.opened.push(args.path); return answer('application/json', 'null', headers('ok')); }
    this.asked.push({cmd, args});
    const a = this.answers[cmd] || STUBS[cmd];
    if (a.pass) return this.send('Fetch.continueRequest', {requestId}).catch(() => {});  // the real answer, unless a test set one
    answer('application/json', JSON.stringify('err' in a ? a.err : a.ok), headers('err' in a ? 'error' : 'ok'));
  }
  send(method, params = {}) {
    return new Promise((ok, no) => { this.calls.set(++this.last, {ok, no}); this.ws.send(JSON.stringify({id:this.last, method, params})); });
  }

  /** Runs `fn(...args)` in the window and returns its result. */
  async ev(fn, ...args) {
    const r = await this.send('Runtime.evaluate', {expression:`(${fn})(...${JSON.stringify(args)})`, awaitPromise:true, returnByValue:true});
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.exception?.value || r.exceptionDetails.text);
    return r.result.value;
  }
  /** Waits until `fn(...args)` is true in the window. */
  until(fn, what, ...args) {
    return retry(async () => `${what}. On screen: ${await this.screen()}`, 15000, () => this.ev(fn, ...args));
  }
  screen() {
    return this.ev(() => JSON.stringify({items:[...document.querySelectorAll('#main .item')].slice(0, 15).map(e => e.dataset.key.split('\\').pop()), notice:document.querySelector('#notice').innerText,
      window:document.querySelector('#modal').hidden ? '' : document.querySelector('#modal').innerText, message:document.querySelector('#toast').innerText, status:document.querySelector('#status').innerText}));
  }

  /* ---------- mouse and keyboard ---------- */
  /** 'Ctrl+Shift+S', 'F2', 'Enter', 'a' */
  async key(combo) {
    const parts = combo.split('+'), name = parts.pop(), modifiers = parts.reduce((n, p) => n | MODS[p], 0), letter = /^[a-z0-9]$/i.test(name);
    const vk = KEYS[name] || (/^F\d+$/.test(name) ? 111 + +name.slice(1) : name.toUpperCase().charCodeAt(0));
    const k = {key:letter ? (modifiers & 8 ? name.toUpperCase() : name.toLowerCase()) : name, code:letter ? (/\d/.test(name) ? 'Digit' : 'Key') + name.toUpperCase() : name, windowsVirtualKeyCode:vk, modifiers};
    await this.send('Input.dispatchKeyEvent', {type:'rawKeyDown', ...k});
    await this.send('Input.dispatchKeyEvent', {type:'keyUp', ...k});
  }
  /** Replaces the text in the box that has the cursor. */
  async type(text) {
    await this.until(() => document.activeElement.matches('input, textarea'), 'a text box with the cursor in it');
    await this.ev(() => document.activeElement.select());
    await this.send('Input.insertText', {text});
  }
  /** Clicks a CSS selector; with `text`, the match containing that text. */
  async click(sel, {text = '', button = 'left', mods = 0, count = 1} = {}) {
    const at = await retry(async () => `something to click: ${sel} ${text}. On screen: ${await this.screen()}`, 15000, () => this.ev((sel, text) => {
      const el = [...document.querySelectorAll(sel)].find(e => e.innerText.includes(text) || !text);
      if (!el) return null;
      const seen = () => { const r = el.getBoundingClientRect(), x = r.x + r.width / 2, y = r.y + Math.min(r.height / 2, 60), hit = document.elementFromPoint(x, y); return hit && el.contains(hit) ? {x, y} : null; };
      if (!seen()) el.scrollIntoView({block:'center'});
      return seen();
    }, sel, text));
    // Sent without waiting in between, or a busy computer could put more than half a second between two clicks.
    const sent = [];
    for (let i = 1; i <= count; i++) for (const type of ['mousePressed', 'mouseReleased']) sent.push(this.send('Input.dispatchMouseEvent', {type, ...at, button, clickCount:i, modifiers:mods}));
    await Promise.all(sent);
  }
  #row(name) { return `#main .item[data-key$="${('\\' + name).replace(/["\\]/g, '\\$&')}"]`; }
  /** Clicks an item in the list. */
  async item(name, o) {
    await this.see(name);
    // Two clicks on the same item within half a second are a double-click, also when they belong to two tests.
    if (this.clicked?.name === name) await sleep(Math.max(0, this.clicked.t + 600 - Date.now()));
    await this.click(this.#row(name), o);
    this.clicked = {name, t:Date.now()};
  }
  async select(...names) {
    for (const [i, n] of names.entries()) await this.item(n, {mods:i ? MODS.Ctrl : 0});
    await this.until(n => document.querySelectorAll('#main .item.sel').length === n, `${names.length} selected`, names.length);
  }

  /* ---------- what is on screen ---------- */
  names() { return this.ev(() => [...document.querySelectorAll('#main .item')].map(e => e.dataset.key.split('\\').pop())); }
  see(name) { return this.until(sel => !!document.querySelector(sel), `“${name}” in the list`, this.#row(name)); }
  notSee(name) { return this.until(sel => !document.querySelector(sel), `“${name}” to leave the list`, this.#row(name)); }
  has(name) { return this.ev(sel => !!document.querySelector(sel), this.#row(name)); }
  /** The text of one item as shown. */
  text(name) { return this.ev(sel => document.querySelector(sel)?.innerText.replace(/\s+/g, ' ').trim(), this.#row(name)); }
  /** Waits for a window (dialog) with this text and returns everything it says. */
  async dialog(text) {
    await this.until(t => !document.querySelector('#modal').hidden && document.querySelector('#modal').innerText.includes(t), `a window saying “${text}”`, text);
    return this.ev(() => document.querySelector('#modal').innerText);
  }
  noDialog() { return this.until(() => document.querySelector('#modal').hidden, 'the window to close'); }
  message(text) { return this.until(t => document.querySelector('#toast').innerText.includes(t), `the message “${text}”`, text); }
  notice(text) { return this.until(t => document.querySelector('#notice').innerText.includes(t), `the line “${text}”`, text); }

  /* ---------- going places ---------- */
  async goto(p) {
    await this.key('Ctrl+L');
    await this.until(() => !!document.querySelector('#pathIn'), 'the address box');
    await this.type(p);
    await this.key('Enter');
    // The last part of the address bar; the folders above it are there before, too.
    await this.until(p => { const c = [...document.querySelectorAll('#crumbs .crumb[data-loc]')].pop(); return !document.querySelector('#pathIn') && !document.querySelector('#notice .spin') && c && c.dataset.loc.replace(/\\+$/, '').toLowerCase() === p; }, `the folder ${p}`, p.replace(/\\+$/, '').toLowerCase());
  }
  async search(q) {
    await this.key('Ctrl+F');
    await this.type(q);
    await this.until(q => document.querySelector('#lochead').innerText.includes(q), `results for “${q}”`, q);
  }

  /* ---------- around each test ---------- */
  /** Back to a clean start: one tab, no search, no window, the folder filled with `tree` again. */
  async reset(tree) {
    await this.ev(() => document.querySelector('#adCancel')?.click());
    await this.until(() => { const c = document.querySelector('#toolClose, #setClose, #mCancel, #cmCancel, #tagCancel, #rdpCancel'); if (c && !document.querySelector('#modal').hidden) c.click(); return document.querySelector('#modal').hidden; }, 'windows to close');
    await this.ev(() => document.querySelector('#main').focus());
    await this.key('Escape'); await this.key('Escape');
    if (await this.ev(() => !document.querySelector('#slot1').hidden)) await this.key('Ctrl+Shift+S');
    while (await this.ev(() => document.querySelectorAll('.tab').length) > 1) { const n = await this.ev(() => document.querySelectorAll('.tab').length); await this.key('Ctrl+W'); await this.until(n => document.querySelectorAll('.tab').length < n, 'the tab to close', n); }
    // Copies that ended with a problem stay in the panel until they are closed.
    await this.until(() => { document.querySelector('#qpanel [data-qact="close"]')?.click(); return document.querySelector('#qpanel').hidden; }, 'the copy panel to empty');
    await this.goto(this.home);
    await remove(this.dir);
    make(this.dir, tree);
    this.problems.length = 0;
    this.opened.length = 0; this.asked.length = 0; this.answers = {};
    await this.goto(this.dir);
  }
  /** What went wrong inside the window since the last reset. */
  check() { assert.deepEqual(this.problems, [], 'errors inside the window'); }

  async quit() {
    // The way a person does it. Ending the process instead leaves crash reports behind.
    if (this.proc.exitCode === null) {
      await this.click('#wClose').catch(() => {});
      if (await Promise.race([this.gone.then(() => 'gone'), sleep(8000)]) !== 'gone') { this.proc.kill(); await this.gone; }
    }
    this.ws.onclose = null; this.ws.close();
  }
  /** Removes what the tests put in the Recycle Bin. Only that: `trash_purge` without ids would empty all of it. */
  async clearBin() {
    const n = await this.ev(async home => {
      const { invoke } = window.__TAURI__.core, inside = p => (p.toLowerCase() + '\\').startsWith(home.toLowerCase() + '\\');
      const ids = (await invoke('trash_list')).filter(x => inside(x.original)).map(x => x.id);
      if (ids.length) await invoke('trash_purge', {ids});
      return ids.length;
    }, this.home);
    return n;
  }
  async stop() {
    try { await this.clearBin(); } finally {
      await this.quit();
      await remove(this.home);
    }
  }
}
