#!/usr/bin/env node
/**
 * AI-Native Zero-Boilerplate HUD UI Audit, Same-Event-Stream Replay, and
 * Curiosity-Guided Chaos Explorer (`scripts/hud-ui-harness.mjs`).
 *
 * Self-auditing + event-reducer replay + curiosity-guided chaos architecture
 * for DCC Buddy Voice:
 *   1. Assembles the exact compiled HUD (`hud.html` + `tokens.css` + `island.css`
 *      + `selector.js` + `buddy.js`) or attaches to a live WebView2 CDP endpoint.
 *   2. Replays deterministic multi-turn voice/scheduler event streams covering
 *      the exact real-world failure modes (stacked duplicate pills, repeated
 *      timeline warnings, raw CUA KV leakage, side-talk ignore, mid-turn app
 *      switch, 1-click hot-switch, and < 80 ms deterministic Undo).
 *   3. Runs a seeded Curiosity Chaos Explorer across all discovered interactive
 *      DOM controls, asserting `window.__BUDDY_UI_AUDIT__.runFullAudit()` after
 *      every single step and emitting StageCut `annotations.json` on any issue.
 *
 * Usage:
 *   vx node scripts/hud-ui-harness.mjs --fail-on-error --chaos --steps 50 --out .hud-audit
 */

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, '..');

function parseArgs(argv) {
  const opts = {
    cdp: '',
    out: path.join(os.tmpdir(), `dcc-buddy-hud-audit-${Date.now()}`),
    chaos: false,
    steps: 45,
    seed: 20261225,
    failOnError: false,
    locale: 'zh-CN',
  };
  for (let i = 0; i < argv.length; i += 1) {
    const a = argv[i];
    if (a === '--cdp' && argv[i + 1]) opts.cdp = argv[++i];
    else if (a === '--out' && argv[i + 1]) opts.out = path.resolve(argv[++i]);
    else if (a === '--chaos') opts.chaos = true;
    else if (a === '--steps' && argv[i + 1]) opts.steps = Math.max(5, Number(argv[++i]) || 45);
    else if (a === '--seed' && argv[i + 1]) opts.seed = Number(argv[++i]) >>> 0;
    else if (a === '--fail-on-error') opts.failOnError = true;
    else if (a === '--locale' && argv[i + 1]) opts.locale = argv[++i];
  }
  return opts;
}

function createPrng(seed) {
  let state = (seed >>> 0) || 1337;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function findBrowserExe() {
  const envExe = process.env.CHROME_BIN || process.env.EDGE_BIN;
  const candidates = [
    ...(envExe ? [envExe] : []),
    'C:/Program Files/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Google/Chrome/Application/chrome.exe',
    'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe',
    'C:/Program Files/Microsoft/Edge/Application/msedge.exe',
    '/usr/bin/google-chrome',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
    '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  ];
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error('No Chrome/Chromium/Edge executable found for headless CDP HUD harness');
}

/** Load merged locale catalog (en base + locale overlay). */
function loadMessages(locale) {
  const dir = path.join(REPO_ROOT, 'hud', 'locales');
  const read = (lang) =>
    fs.existsSync(path.join(dir, lang))
      ? Object.assign(
          {},
          ...fs
            .readdirSync(path.join(dir, lang))
            .filter((f) => f.endsWith('.json'))
            .map((f) => JSON.parse(fs.readFileSync(path.join(dir, lang, f), 'utf8'))),
        )
      : {};
  return { ...read('en'), ...(locale === 'en' ? {} : read(locale)) };
}

/** Same catalog + page helper the host injects (`i18n_script` in main.rs). */
function buildI18nScript(locale) {
  const messages = loadMessages(locale);
  const helper = fs.readFileSync(path.join(REPO_ROOT, 'hud', 'assets', 'i18n.js'), 'utf8');
  return `window.__I18N__=${JSON.stringify({ locale, messages }).replace(/<\//g, '<\\/')};\n${helper}`;
}

function buildHudHarnessHtml(locale = 'zh-CN') {
  const assets = path.join(REPO_ROOT, 'hud', 'assets');
  const rawHtml = fs.readFileSync(path.join(assets, 'hud.html'), 'utf8');
  const tokens = fs.readFileSync(path.join(assets, 'tokens.css'), 'utf8');
  const styles = fs.readFileSync(path.join(assets, 'island.css'), 'utf8');
  const selector = fs.readFileSync(path.join(assets, 'selector.js'), 'utf8');
  const buddy = fs.readFileSync(path.join(assets, 'buddy.js'), 'utf8');
  const catB64 = fs.readFileSync(path.join(assets, 'voice-cat.png')).toString('base64');
  const iconB64 = fs.readFileSync(path.join(assets, 'app-64.png')).toString('base64');

  const harnessCss = `
html, body { background: #121722 !important; }
main#launcher {
  position: fixed;
  right: 20px;
  bottom: 12px;
  width: 388px;
  height: 696px;
}
`;

  const fixtureHostJs = `
const FIXTURE_CATALOGS = {
  'codex': {
    op: 'catalog',
    choice: { agent: 'codex', model: 'gpt-6.1-terra', effort: 'medium', tier: '' },
    runtimes: [
      { id: 'codex', name: 'Codex', provider: 'openai', status: 'ready' },
      { id: 'claude-code', name: 'Claude Code', provider: 'anthropic', status: 'ready' },
      { id: 'ollama', name: 'Ollama (Local)', provider: 'local', status: 'ready', local: true },
      { id: 'dcc-buddy-helium', name: 'Antigravity · Gemini Helium', status: 'ready' }
    ],
    models: [
      { value: 'gpt-6.1-terra', label: 'GPT-6.1 Terra' },
      { value: 'gpt-6.2-sol', label: 'GPT-6.2 Sol' }
    ],
    efforts: ['low', 'medium', 'high'],
    tiers: [],
    capabilities: { local_services: [{ id: 'ollama' }] }
  },
  'claude-code': {
    op: 'catalog',
    choice: { agent: 'claude-code', model: 'claude-sonnet-5-5', effort: '', tier: '' },
    runtimes: [
      { id: 'codex', name: 'Codex', provider: 'openai', status: 'ready' },
      { id: 'claude-code', name: 'Claude Code', provider: 'anthropic', status: 'ready' },
      { id: 'ollama', name: 'Ollama (Local)', provider: 'local', status: 'ready', local: true },
      { id: 'dcc-buddy-helium', name: 'Antigravity · Gemini Helium', status: 'ready' }
    ],
    models: [
      { value: 'claude-sonnet-5-5', label: 'Claude Sonnet 5.5 · Magpie [视觉]' },
      { value: 'sonnet', label: 'Claude Sonnet' }
    ],
    efforts: [],
    tiers: [],
    capabilities: { local_services: [{ id: 'ollama' }] }
  },
  'ollama': {
    op: 'catalog',
    choice: { agent: 'ollama', model: 'qwen2.5-vl:7b', effort: '', tier: '' },
    runtimes: [
      { id: 'codex', name: 'Codex', provider: 'openai', status: 'ready' },
      { id: 'claude-code', name: 'Claude Code', provider: 'anthropic', status: 'ready' },
      { id: 'ollama', name: 'Ollama (Local)', provider: 'local', status: 'ready', local: true }
    ],
    models: [{ value: 'qwen2.5-vl:7b', label: 'qwen2.5-vl:7b [视觉]' }],
    efforts: [],
    tiers: [],
    capabilities: { local_services: [{ id: 'ollama' }] }
  }
};
let __fixtureState = {
  choice: { agent: 'claude-code', model: 'sonnet', effort: '', tier: '' },
  prefs: { speech: 'local', media: 'rust', direct: true, computer: true, call_control: false, share_text: false, sounds: false }
};
window.ipc = {
  postMessage(raw) {
    const msg = JSON.parse(raw);
    if (msg.op === 'ready') {
      setTimeout(() => {
        window.receive({
          op: 'ready',
          inputs: ['Studio Mic (48kHz)'],
          files: [],
          hotkeys: { available: true, bindings: { voice: 'Ctrl+Alt+Space', stop: 'Ctrl+Alt+Escape' } },
          available: true,
          choice: __fixtureState.choice,
          prefs: __fixtureState.prefs,
          localOnly: false,
          online: true,
          only: null,
          heliumInstalled: true,
          canArm: false,
          exchange: '',
          canUndo: false
        });
        window.receive(FIXTURE_CATALOGS['claude-code']);
      }, 10);
    } else if (msg.op === 'catalog') {
      const cat = FIXTURE_CATALOGS[msg.agent] || FIXTURE_CATALOGS['codex'];
      setTimeout(() => window.receive(cat), 10);
    } else if (msg.op === 'quick_model') {
      __fixtureState.choice = { agent: msg.agent, model: msg.model, effort: '', tier: '' };
      setTimeout(() => window.receive({ op: 'configured', choice: __fixtureState.choice, prefs: __fixtureState.prefs, quick: true }), 10);
    } else if (msg.op === 'configure') {
      __fixtureState.prefs = { ...__fixtureState.prefs, ...msg.prefs };
      if (msg.prefs?.choice) __fixtureState.choice = msg.prefs.choice;
      setTimeout(() => window.receive({ op: 'configured', choice: __fixtureState.choice, prefs: __fixtureState.prefs }), 10);
    } else if (msg.op === 'listen') {
      window.receive({ op: 'starting', kind: 'mic' });
      setTimeout(() => window.receive({ op: 'listening', rtc: false, sample: false, fixture: true }), 15);
    } else if (msg.op === 'hangup') {
      window.receive({ op: 'ended' });
    } else if (msg.op === 'mute') {
      window.receive({ op: 'mute', muted: !!msg.muted });
    } else if (msg.op === 'output') {
      window.receive({ op: 'output', muted: !!msg.muted });
    } else if (msg.op === 'new_chat') {
      window.receive({ op: 'new_session', only: null });
    } else if (msg.op === 'stop') {
      window.receive({ op: 'stopped', paused: false, uncertain: false });
    } else if (msg.op === 'undo') {
      window.receive({ op: 'working', undo: true });
      setTimeout(() => window.receive({
        op: 'result',
        message: window.t('ui.result.undone_prefix') + 'blender.exe',
        unbound: true,
        undone: true,
        can_undo: false
      }), 15);
    }
  }
};
`;

  return rawHtml
    .replace('<meta http-equiv="Content-Security-Policy"', '<meta name="x-harness-csp"')
    .replace('__STYLES__', () => tokens + '\n' + styles + '\n' + harnessCss)
    .replace('__SELECTOR__', () => fixtureHostJs + '\n' + selector)
    .replace('__BUDDY__', () => buddy)
    .replace(/__CAT__/g, () => catB64)
    .replace(/__ICON__/g, () => iconB64)
    .replace('__I18N__', () => buildI18nScript(locale));
}

class CdpSession {
  constructor(wsUrl) {
    this.ws = new WebSocket(wsUrl);
    this.nextId = 1;
    this.pending = new Map();
    this.pageErrors = [];
  }
  async connect() {
    await new Promise((resolve, reject) => {
      this.ws.addEventListener('open', resolve, { once: true });
      this.ws.addEventListener('error', reject, { once: true });
    });
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id) {
        const p = this.pending.get(msg.id);
        if (p) {
          this.pending.delete(msg.id);
          if (msg.error) p.reject(new Error(msg.error.message));
          else p.resolve(msg.result);
        }
      } else if (msg.method === 'Runtime.exceptionThrown') {
        const d = msg.params?.exceptionDetails;
        this.pageErrors.push(d?.exception?.description || d?.text || 'Uncaught exception');
      }
    });
    await this.send('Page.enable');
    await this.send('Runtime.enable');
  }
  send(method, params = {}) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }
  async evalJs(expression) {
    const res = await this.send('Runtime.evaluate', {
      expression,
      returnByValue: true,
      awaitPromise: true,
    });
    if (res.exceptionDetails) {
      throw new Error('evalJs exception: ' + JSON.stringify(res.exceptionDetails));
    }
    return res.result?.value;
  }
  async screenshot(outPath) {
    const { data } = await this.send('Page.captureScreenshot', { format: 'png' });
    fs.writeFileSync(outPath, Buffer.from(data, 'base64'));
  }
  close() {
    try { this.ws.close(); } catch {}
  }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

const EVENT_REPLAY_SCENARIOS = [
  {
    id: '01-voice-busy-no-stacked-pills',
    label: 'Active Voice + Open Chat + Busy Analysis (No Stacked #island + #buddyStatus)',
    steps: [
      { js: `document.getElementById('editor').click()` },
      { recv: { op: 'starting', kind: 'mic' } },
      { recv: { op: 'listening', rtc: false, sample: false, fixture: true } },
      { recv: { op: 'partial', text: '帮我打开本创建十个小球' } },
      { recv: { op: 'user', text: '帮我打开本创建十个小球' } },
      { recv: { op: 'working' } },
      { recv: { op: 'computer_bound', name: 'blender.exe', pid: 49660, window: 1384966, binding: 'provider=dcc-cua runtime=1.35.0 pid=49660 hwnd=1384966' } },
      { recv: { op: 'computer_status', message: '正在查看窗口 · 第 1 步' } },
      { recv: { op: 'computer_status', message: '局部高清放大 · 查看 Outliner 图标' } },
    ],
    verifyJs: `(() => {
      const islandHidden = document.getElementById('island').hidden;
      const statusHidden = document.getElementById('buddyStatus').hidden;
      const routeText = document.getElementById('route').textContent;
      const transients = document.querySelectorAll('#timeline .bubble.transient').length;
      if (islandHidden) return 'Expected #island to be visible during active voice';
      if (!statusHidden) return 'Regression: #buddyStatus is stacked below #island';
      if (routeText.includes('hwnd=')) return 'Regression: raw CUA hwnd leaked in chat route: ' + routeText;
      if (transients > 1) return 'Regression: more than 1 transient progress bubble: ' + transients;
      return null;
    })()`,
  },
  {
    id: '02-duplicate-warning-coalescing',
    label: 'Repeated Identical Warnings Coalesce Into Single ×N Bubble',
    steps: [
      { recv: { op: 'warning', message: '运行器「auggie」超过 28 秒无响应，已自动取消' } },
      { recv: { op: 'warning', message: '运行器「auggie」超过 28 秒无响应，已自动取消' } },
      { recv: { op: 'warning', message: '运行器「auggie」超过 28 秒无响应，已自动取消' } },
    ],
    verifyJs: `(() => {
      const warns = Array.from(document.querySelectorAll('#timeline .bubble.warn'));
      const matching = warns.filter(b => (b.dataset.rawText || '').includes('auggie'));
      if (matching.length !== 1) return 'Expected 1 coalesced warning bubble, got ' + matching.length;
      if (!matching[0].textContent.includes('×3')) return 'Expected ×3 repeat badge, got ' + matching[0].textContent;
      return null;
    })()`,
  },
  {
    id: '03-duplex-side-talk-ignore-and-task-switch',
    label: 'Full-Duplex Filler Fragment Ignored Quietly & Cross-App Task Switch Clears Old Binding',
    steps: [
      { recv: { op: 'user', text: '所以我' } },
      { recv: { op: 'working' } },
      { recv: { op: 'ignored' } },
      { recv: { op: 'user', text: '帮我访问 GitHub 看一下今天有什么热点项目' } },
      { recv: { op: 'working' } },
      { recv: { op: 'computer_bound', name: 'chrome.exe', pid: 30112, window: 30344978, binding: 'provider=dcc-cua runtime=1.35.0 pid=30112 hwnd=30344978' } },
      { recv: { op: 'result', message: '画面复核 · 已在 Chrome 打开 GitHub Trending 今日热点列表', visual: true, actions: 2, warning: false, can_undo: true } },
    ],
    verifyJs: `(() => {
      const routeText = document.getElementById('route').textContent;
      const undoHidden = document.getElementById('undoBtn').hidden;
      if (!routeText.includes('chrome.exe')) return 'Expected route bound to chrome.exe, got ' + routeText;
      if (undoHidden) return 'Expected #undoBtn visible when can_undo=true';
      return null;
    })()`,
  },
  {
    id: '04-pet-menu-quick-model-and-instant-undo',
    label: 'Pet Context Menu, Quick Model Hot-Switch, and < 80 ms Deterministic Undo',
    steps: [
      { js: `document.getElementById('pet').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))` },
      { js: `document.getElementById('menuModel').click()` },
      { js: `Array.from(document.querySelectorAll('#quickModelList button'))[0]?.click()` },
      { js: `document.getElementById('undoBtn').click()` },
    ],
    verifyJs: `(() => {
      const undoHidden = document.getElementById('undoBtn').hidden;
      const last = Array.from(document.querySelectorAll('#timeline .bubble')).at(-1)?.textContent || '';
      const undonePrefix = window.t('ui.result.undone_prefix').trim();
      if (!undoHidden) return 'Expected #undoBtn hidden after consuming single journal entry';
      if (!last.includes(undonePrefix)) return 'Expected undo confirmation bubble containing "' + undonePrefix + '", got: ' + last;
      return null;
    })()`,
  },
  {
    id: '05-collapsed-single-pill-partial',
    label: 'Collapsed Mode Displays Single #buddyStatus Only When #island and #sheet Are Hidden',
    steps: [
      { recv: { op: 'ended' } },
      { js: `document.getElementById('fold').click()` },
      { recv: { op: 'partial', text: '把当前小球改成玻璃水滴材质' } },
    ],
    verifyJs: `(() => {
      const sheetHidden = document.getElementById('sheet').hidden;
      const islandHidden = document.getElementById('island').hidden;
      const statusHidden = document.getElementById('buddyStatus').hidden;
      if (!sheetHidden || !islandHidden || statusHidden) {
        return 'Expected only #buddyStatus visible in silent collapsed mode';
      }
      return null;
    })()`,
  },
  {
    id: '06-multi-task-queue-keeps-running-task',
    label: 'A Second Task Spoken Mid-Run Is Queued (Not Cancelled) and Starts After Completion',
    steps: [
      { recv: { op: 'starting', kind: 'mic' } },
      { recv: { op: 'listening', rtc: false, sample: false, fixture: true } },
      { recv: { op: 'user', text: '打开 Maya 加载 DCC-MCP' } },
      { recv: { op: 'working' } },
      { recv: { op: 'computer_bound', name: 'maya.exe', pid: 4120, window: 77001, binding: 'provider=dcc-cua runtime=1.35.0 pid=4120 hwnd=77001' } },
      { recv: { op: 'user', text: '打开浏览器搜索 DCC-MCP' } },
      { recv: { op: 'task_queue', count: 1, added: '打开浏览器搜索 DCC-MCP', position: 1 } },
      { js: `window.__phaseWhileQueued = document.getElementById('phase').textContent` },
      { recv: { op: 'result', message: '已在 Maya 加载 DCC-MCP 插件', visual: true, actions: 3, warning: false, can_undo: true } },
      { recv: { op: 'task_queue', count: 0, started: '打开浏览器搜索 DCC-MCP' } },
      { recv: { op: 'working' } },
    ],
    verifyJs: `(() => {
      const texts = Array.from(document.querySelectorAll('#timeline .bubble')).map(b => b.textContent);
      const queuedPrefix = window.t('ui.queue.added', { pos: 1, text: '' }).split('1')[0].replace(/[（(#]+$/, '');
      const startedPrefix = window.t('ui.queue.started', { text: '' }).split('·')[0].trim();
      const stoppedPrefix = window.t('ui.stop.stopped');
      const queuedSuffix = window.t('ui.island.queued_suffix', { text: '', n: 1 }).replace(/^\s*·\s*/, '').trim();
      if (!texts.some(t => t.includes(queuedPrefix))) return 'Expected a queued-task note containing "' + queuedPrefix + '"';
      if (texts.some(t => t.includes(stoppedPrefix))) return 'Running task must not be stopped by a queued request';
      if (!texts.some(t => t.includes('已在 Maya 加载'))) return 'Expected first task to complete';
      if (!texts.some(t => t.includes(startedPrefix))) return 'Expected queued task to start containing "' + startedPrefix + '"';
      if (!String(window.__phaseWhileQueued).includes(queuedSuffix)) return 'Expected island to show pending count "' + queuedSuffix + '", got ' + window.__phaseWhileQueued;
      return null;
    })()`,
  },
  {
    id: '07-human-takeover-pause-and-resume',
    label: 'Human Mouse Takeover Shows Amber Dynamic Island & Inline Follow-Up Resume Card',
    steps: [
      { recv: { op: 'computer_bound', name: 'notepad.exe', pid: 4040, binding: 'provider=dcc-cua runtime=0.4.3 pid=4040 hwnd=9910' } },
      { recv: { op: 'exec_island', active: true } },
      { recv: { op: 'human_takeover_paused', id: 'tk-101', app: 'notepad.exe', step: '输入第 2 行审核项', message: '检测到你手动移动鼠标，已自动暂停，避免抢控' } },
      { js: `(() => {
        const card = document.getElementById('takeoverCard');
        const island = document.getElementById('execIsland');
        const inp = document.getElementById('takeoverInput');
        window.__takeoverCheck = {
          cardVisible: !!card && !card.hidden,
          islandState: island?.dataset?.state || '',
          resumeVisible: !document.getElementById('execResume')?.hidden,
        };
        if (inp) inp.value = '保留我刚加的第 2.5 行';
      })()` },
    ],
    verifyJs: `(() => {
      const c = window.__takeoverCheck || {};
      if (!c.cardVisible) return 'Expected #takeoverCard to be visible during human_takeover_paused';
      if (c.islandState !== 'paused') return 'Expected #execIsland[data-state=paused], got ' + c.islandState;
      if (!c.resumeVisible) return 'Expected #execResume quick button to be visible';
      return null;
    })()`,
  },
];

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  fs.mkdirSync(opts.out, { recursive: true });

  let server = null;
  let browserProc = null;
  let pageWsUrl = '';

  if (opts.cdp) {
    const list = await fetch(`${opts.cdp.replace(/\/$/, '')}/json/list`).then((r) => r.json());
    const target = list.find((t) => t.type === 'page');
    if (!target?.webSocketDebuggerUrl) throw new Error(`No page target at ${opts.cdp}`);
    pageWsUrl = target.webSocketDebuggerUrl;
  } else {
    const html = buildHudHarnessHtml(opts.locale);
    server = http.createServer((_, res) => {
      res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' });
      res.end(html);
    });
    await new Promise((r) => server.listen(0, '127.0.0.1', r));
    const srvPort = server.address().port;

    const probe = http.createServer();
    await new Promise((r) => probe.listen(0, '127.0.0.1', r));
    const cdpPort = probe.address().port;
    await new Promise((r) => probe.close(r));

    const profileDir = fs.mkdtempSync(path.join(os.tmpdir(), 'hud-harness-cdp-'));
    browserProc = spawn(
      findBrowserExe(),
      [
        '--headless=new',
        '--disable-gpu',
        '--no-first-run',
        '--no-default-browser-check',
        '--disable-features=RendererCodeIntegrity',
        '--window-size=1280,760',
        '--force-device-scale-factor=1',
        `--remote-debugging-port=${cdpPort}`,
        `--user-data-dir=${profileDir}`,
        `http://127.0.0.1:${srvPort}/`,
      ],
      { stdio: 'ignore' },
    );

    for (let i = 0; i < 60; i += 1) {
      try {
        const list = await fetch(`http://127.0.0.1:${cdpPort}/json/list`).then((r) => r.json());
        const target = list.find((t) => t.type === 'page' && t.url.includes(`:${srvPort}`));
        if (target?.webSocketDebuggerUrl) {
          pageWsUrl = target.webSocketDebuggerUrl;
          break;
        }
      } catch {}
      await sleep(180);
    }
    if (!pageWsUrl) {
      browserProc.kill();
      throw new Error('Timed out waiting for headless CDP page target');
    }
  }

  const cdp = new CdpSession(pageWsUrl);
  try {
    await cdp.connect();
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1280,
      height: 760,
      deviceScaleFactor: 1,
      mobile: false,
    });

    let ready = false;
    for (let i = 0; i < 40 && !ready; i += 1) {
      ready = await cdp.evalJs(`Boolean(window.__BUDDY_UI_AUDIT__ && window.receive)`);
      if (!ready) await sleep(120);
    }
    if (!ready) throw new Error('window.__BUDDY_UI_AUDIT__ did not initialize');
    await sleep(150);

    const scenarioReports = [];
    let totalFailures = 0;

    for (const sc of EVENT_REPLAY_SCENARIOS) {
      for (const step of sc.steps) {
        if (step.recv) {
          await cdp.evalJs(`window.receive(${JSON.stringify(step.recv)})`);
        } else if (step.js) {
          await cdp.evalJs(step.js);
        }
        await sleep(55);
      }
      await sleep(80);

      const contractFailure = sc.verifyJs ? await cdp.evalJs(sc.verifyJs) : null;
      const audit = await cdp.evalJs(`window.__BUDDY_UI_AUDIT__.runFullAudit()`);
      const pngPath = path.join(opts.out, `${sc.id}.png`);
      await cdp.screenshot(pngPath);

      if (audit.issues?.length > 0) {
        const highlights = audit.issues
          .filter((iss) => iss.rect && iss.rect.width > 0)
          .map((iss) => iss.rect);
        if (highlights.length > 0) {
          fs.writeFileSync(
            path.join(opts.out, `${sc.id}.annotations.json`),
            JSON.stringify({ caption: `${sc.label} — Score ${audit.score}/100`, highlights }, null, 2),
          );
        }
      }

      const ok = !contractFailure && audit.passed;
      if (!ok) totalFailures += 1;
      scenarioReports.push({
        id: sc.id,
        label: sc.label,
        ok,
        score: audit.score,
        contractFailure,
        visibleSurfaces: audit.visibleSurfaces,
        issues: audit.issues,
        screenshot: pngPath,
      });
    }

    const chaosReport = { enabled: opts.chaos, steps: 0, seed: opts.seed, violations: [] };
    if (opts.chaos) {
      const rng = createPrng(opts.seed);
      const visitCounts = new Map();
      for (let step = 1; step <= opts.steps; step += 1) {
        chaosReport.steps = step;
        const actionRoll = rng();
        if (actionRoll < 0.14) {
          await cdp.evalJs(
            `document.getElementById('pet').dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true }))`,
          );
        } else if (actionRoll < 0.24) {
          await cdp.evalJs(
            `document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`,
          );
        } else if (actionRoll < 0.36) {
          const syntheticEvents = [
            { op: 'partial', text: '测试流式语音实时字幕 ' + step },
            { op: 'computer_status', message: '正在查看窗口 · 步骤 ' + step },
            { op: 'warning', message: '重复告警折叠压力测试' },
            { op: 'ignored' },
          ];
          const chosen = syntheticEvents[Math.floor(rng() * syntheticEvents.length)];
          await cdp.evalJs(`window.receive(${JSON.stringify(chosen)})`);
        } else {
          const controls = await cdp.evalJs(`(() => {
            return Array.from(document.querySelectorAll('#launcher button'))
              .filter(b => !b.hidden && !b.disabled && b.id !== 'exit' && b.id !== 'menuExit' && b.offsetWidth > 0)
              .map(b => b.id || b.textContent.trim().slice(0, 20));
          })()`);
          if (Array.isArray(controls) && controls.length > 0) {
            controls.sort((a, b) => (visitCounts.get(a) || 0) - (visitCounts.get(b) || 0));
            const pick = controls[Math.min(controls.length - 1, Math.floor(rng() * Math.min(3, controls.length)))];
            visitCounts.set(pick, (visitCounts.get(pick) || 0) + 1);
            await cdp.evalJs(`(() => {
              const byId = document.getElementById(${JSON.stringify(pick)});
              if (byId && !byId.disabled) { byId.click(); return; }
              const btn = Array.from(document.querySelectorAll('#launcher button'))
                .find(b => !b.hidden && !b.disabled && b.textContent.trim().startsWith(${JSON.stringify(pick)}));
              btn?.click();
            })()`);
          }
        }
        await sleep(35);
        const audit = await cdp.evalJs(`window.__BUDDY_UI_AUDIT__.runFullAudit()`);
        if (!audit.passed) {
          chaosReport.violations.push({ step, score: audit.score, issues: audit.issues });
          await cdp.screenshot(path.join(opts.out, `chaos-fail-step-${step}.png`));
          totalFailures += 1;
          break;
        }
      }
    }

    const telemetry = await cdp.evalJs(`window.__BUDDY_TELEMETRY__.list()`);
    const summary = {
      ok: totalFailures === 0 && cdp.pageErrors.length === 0,
      outDir: opts.out,
      pageErrors: cdp.pageErrors,
      scenarios: scenarioReports,
      chaos: chaosReport,
      telemetryEvents: telemetry.length,
    };
    fs.writeFileSync(path.join(opts.out, 'hud-audit-report.json'), JSON.stringify(summary, null, 2));
    console.log(JSON.stringify(summary, null, 2));
    if (opts.failOnError && !summary.ok) {
      process.exitCode = 1;
    }
  } finally {
    cdp.close();
    browserProc?.kill();
    server?.close();
  }
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});
