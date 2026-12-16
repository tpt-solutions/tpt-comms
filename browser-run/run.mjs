// Browser run for tpt-comms (T13). Drives headless Chrome over the DevTools protocol.
// Needs the harness server first:
//   TPT_COMMS_HARNESS_DB=<file> cargo test serve_for_browser_run -- --ignored --nocapture
// then: OUTBOX_DIR=<harness folder>/outbox node browser-run/run.mjs   (Windows Chrome at the path below)
import { spawn } from 'node:child_process';
import { writeFileSync, mkdtempSync, readdirSync, readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname } from 'node:path';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

// Output folder: the folder this script is in, unless OUT_DIR is set.
const SCRATCH = process.env.OUT_DIR || dirname(fileURLToPath(import.meta.url));
writeFileSync(`${SCRATCH}/upload-test.txt`, 'hello from the browser run\n');
// Where the server is. Loopback by default; set BASE_URL=http://100.64.0.1:8080 for the mesh test address.
const BASE = process.env.BASE_URL || 'http://127.0.0.1:8080';
const MESH = Boolean(process.env.MESH);
// The server's outbox folder: <harness db folder>/outbox. Required, because the invite link is read from it.
const OUTBOX = process.env.OUTBOX_DIR;
if (!OUTBOX) throw new Error('set OUTBOX_DIR to the harness outbox folder (the outbox folder next to the harness database)');

/// Waits for the invite email to `address` to appear in the outbox, and returns the link in it.
async function latestInviteLink(address) {
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    for (const name of readdirSync(OUTBOX).filter(n => n.endsWith('.eml')).sort().reverse()) {
      const text = readFileSync(join(OUTBOX, name), 'utf8');
      if (text.includes(`To: ${address}\r\n`)) {
        const m = text.match(/http[^\s]+invite=[^\s]+/);
        if (m) return m[0];
      }
    }
    await new Promise(r => setTimeout(r, 200));
  }
  throw new Error(`no invite email for ${address} in ${OUTBOX}`);
}
const CHROME = 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
const PORT = 9333;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const results = [];
const check = (name, ok, detail = '') => { results.push({ name, ok, detail }); console.log(`${ok ? 'PASS' : 'FAIL'} ${name} ${detail}`); };

const chrome = spawn(CHROME, [
  '--headless=new', `--remote-debugging-port=${PORT}`,
  `--user-data-dir=${mkdtempSync(join(tmpdir(), 'tpt-browser-'))}`,
  '--no-first-run', '--disable-gpu', '--window-size=1200,800', 'about:blank',
], { stdio: 'ignore' });

let targets;
for (let i = 0; i < 50; i++) {
  try { targets = await (await fetch(`http://127.0.0.1:${PORT}/json/list`)).json(); break; } catch { await sleep(200); }
}
const page = targets.find((t) => t.type === 'page');
const ws = new WebSocket(page.webSocketDebuggerUrl);
await new Promise((r) => ws.addEventListener('open', r));
let nextId = 1;
const pending = new Map();
const consoleErrors = [];
ws.addEventListener('message', (ev) => {
  const msg = JSON.parse(ev.data);
  if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
  if (msg.method === 'Runtime.exceptionThrown') consoleErrors.push(msg.params.exceptionDetails.text);
  if (msg.method === 'Runtime.consoleAPICalled' && msg.params.type === 'error') consoleErrors.push(msg.params.args.map((a) => a.value ?? a.description).join(' '));
});
const send = (method, params = {}) => new Promise((resolve) => {
  const id = nextId++;
  pending.set(id, resolve);
  ws.send(JSON.stringify({ id, method, params }));
});
const evaluate = async (expr) => {
  const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
  if (r.result.exceptionDetails) throw new Error(r.result.exceptionDetails.text);
  return r.result.result.value;
};
const waitFor = async (expr, what, ms = 15000) => {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (await evaluate(`!!(${expr})`)) return true;
    await sleep(250);
  }
  throw new Error(`timed out waiting for ${what}`);
};
// Sets a Leptos-bound input the way a user would: native value setter, then an input event.
const typeInto = (selector, text) => evaluate(`(() => {
  const el = document.querySelector(${JSON.stringify(selector)});
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
  setter.call(el, ${JSON.stringify(text)});
  el.dispatchEvent(new Event('input', { bubbles: true }));
  return true;
})()`);
const clickButton = (label) => evaluate(`(() => {
  const b = [...document.querySelectorAll('button')].find((x) => x.textContent.trim() === ${JSON.stringify(label)});
  if (!b) return false; b.click(); return true;
})()`);
const clickChannel = (name) => evaluate(`(() => {
  const b = [...document.querySelectorAll('nav button')].find((x) => x.textContent.trim() === ${JSON.stringify('#' + name)});
  if (!b) return false; b.click(); return true;
})()`);
const hasText = (text) => `[...document.querySelectorAll('li, p, a, span, h2')].some((x) => x.textContent.includes(${JSON.stringify(text)}))`;

try {
  await send('Page.enable'); await send('Runtime.enable'); await send('DOM.enable');
  await send('Emulation.setDeviceMetricsOverride', { width: 1200, height: 800, deviceScaleFactor: 1, mobile: false });

  // 1. Sign in as alice (dev login) and open #general.
  await send('Page.navigate', { url: BASE + '/' });
  await waitFor(`document.querySelector('input[type=email]')`, 'sign-in form');
  await typeInto('input[type=email]', 'alice@tpt.local');
  await clickButton('Sign in');
  await waitFor(`[...document.querySelectorAll('nav button')].some(x => x.textContent.trim() === '#general')`, 'channel list after sign-in');
  check('sign in shows the channel list', true);
  await clickChannel('general');
  await waitFor(`document.querySelector('input[placeholder=message]')`, 'message box');

  // 2. Send a channel message; it should appear in the list.
  const msg = 'browser run hello ' + Date.now();
  await typeInto('input[placeholder=message]', msg);
  await clickButton('Send');
  await waitFor(`[...document.querySelectorAll('ol.messages li')].some(x => x.textContent.includes(${JSON.stringify(msg)}))`, 'live message');
  check('channel message sent and shown live', true, msg);

  // 3. Reload: the session persists and history brings the message back.
  await send('Page.navigate', { url: BASE + '/' });
  await waitFor(`[...document.querySelectorAll('nav button')].some(x => x.textContent.trim() === '#general')`, 'channel list after reload');
  await clickChannel('general');
  await waitFor(`[...document.querySelectorAll('ol.messages li')].some(x => x.textContent.includes(${JSON.stringify(msg)}))`, 'history after reload', 20000);
  check('history shows the message after reload', true);

  // 3b. Presence (mesh mode only): alice's heartbeats come from the mesh address, so she shows as online.
  if (MESH) {
    await waitFor(`[...document.querySelectorAll('aside.members li.online')].some(x => x.textContent.includes('alice@tpt.local'))`, 'alice online in the member list', 25000);
    check('presence: alice shows online from her mesh heartbeat', true);
  }

  // 4. Upload a file and see it listed with a download link.
  const doc = await send('DOM.getDocument', { depth: -1 });
  const input = await send('DOM.querySelector', { nodeId: doc.result.root.nodeId, selector: 'input[type=file]' });
  await send('DOM.setFileInputFiles', { nodeId: input.result.nodeId, files: [`${SCRATCH}/upload-test.txt`] });
  await waitFor(`[...document.querySelectorAll('.files a')].some(a => a.textContent === 'upload-test.txt')`, 'file listed', 20000);
  const href = await evaluate(`[...document.querySelectorAll('.files a')].find(a => a.textContent === 'upload-test.txt').getAttribute('href')`);
  const dl = await fetch(BASE + href, { headers: {} });
  check('file uploaded and listed', true, href);
  check('download route returns the file to a signed-out request is refused', dl.status === 401, `status ${dl.status}`);

  // 5. Search the open channel.
  await typeInto('input[placeholder="words to find"]', 'browser run');
  await clickButton('Search');
  await waitFor(`[...document.querySelectorAll('ol.results li')].some(x => x.textContent.includes(${JSON.stringify(msg)}))`, 'search result', 20000);
  check('search finds the message', true);

  // 6. Admin invites a new person. The page shows a status line, never the link. The link is read
  // from the outbox folder (the server writes each invite email there when no relay is set).
  // The newcomer opens the link from that email and is signed in.
  const newcomer = 'newcomer' + Date.now() + '@tpt.local';
  await typeInto('.invite input[type=email]', newcomer);
  await clickButton('Create link');
  await waitFor(`document.querySelector('p.invite-link') && /Invitation (emailed|saved)/.test(document.querySelector('p.invite-link').textContent)`, 'invite status line', 15000);
  const statusText = await evaluate(`document.querySelector('p.invite-link').textContent`);
  check('invite status shows the link is not on screen', !statusText.includes('invite='), statusText);
  const link = await latestInviteLink(newcomer);
  check('invite email reached the outbox with a link', link.includes('/?invite='));
  // The newcomer is on their own device. Clearing local storage drops the admin's device ID,
  // so the invite binds a new device, as it would on the newcomer's own browser.
  await evaluate('localStorage.clear()');
  await send('Page.navigate', { url: link });
  await waitFor(`[...document.querySelectorAll('nav button')].some(x => x.textContent.trim() === '#general')`, 'signed in via invite', 20000);
  const url_now = await evaluate('location.search');
  check('invite link signs the newcomer in and clears the token from the address', url_now === '' || !url_now.includes('invite='), `search="${url_now}"`);

  // 7. Screenshot of the signed-in newcomer view.
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(`${SCRATCH}/browser-run.png`, Buffer.from(shot.result.data, 'base64'));
  check('screenshot saved', true, `${SCRATCH}/browser-run.png`);

  check('no JavaScript errors in the page', consoleErrors.length === 0, consoleErrors.join(' | '));
} catch (e) {
  check('browser run completed', false, e.message);
} finally {
  ws.close();
  chrome.kill();
  const failed = results.filter((r) => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} checks passed`);
  process.exit(failed ? 1 : 0);
}
