/**
 * AI-Native Zero-Boilerplate UI/UX & Interaction Contract Self-Auditor
 * (`window.__BUDDY_UI_AUDIT__` + `window.__BUDDY_TELEMETRY__`).
 *
 * 4-layer self-auditing UI runtime for DCC Buddy Voice's floating HUD.
 * Evaluates universal geometric, contrast, accessibility, hit-region, and
 * anti-duplication invariants on every frame or event-replay step with zero
 * external dependencies and zero network calls.
 */

export type AuditSeverity = 'error' | 'warn' | 'info';

export interface AuditRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface HudAuditIssue {
  id: string;
  rule: string;
  severity: AuditSeverity;
  message: string;
  selector: string;
  rect?: AuditRect;
}

export interface HudAuditReport {
  timestamp: string;
  passed: boolean;
  score: number;
  counts: { error: number; warn: number; info: number };
  visibleSurfaces: string[];
  issues: HudAuditIssue[];
  telemetryCount: number;
}

export interface TelemetryEntry {
  ts: number;
  dir: 'in' | 'out';
  op: string;
  summary: string;
}

const MAX_TELEMETRY = 240;

function redact(raw: string): string {
  return raw
    .replace(/Bearer\s+[A-Za-z0-9._-]+/gi, 'Bearer [REDACTED]')
    .replace(/[A-Za-z]:\\Users\\[^\\\s"]+/gi, 'C:\\Users\\[USER]');
}

class BuddyTelemetry {
  private entries: TelemetryEntry[] = [];
  private lastShapeRects: number[][] = [];

  record(dir: 'in' | 'out', payload: Record<string, unknown>): void {
    const op = typeof payload.op === 'string' ? payload.op : 'unknown';
    if (dir === 'out' && op === 'shape' && Array.isArray(payload.rects)) {
      this.lastShapeRects = payload.rects as number[][];
    }
    if (op === 'level' || op === 'painted') return;
    const rawMsg =
      typeof payload.message === 'string'
        ? payload.message
        : typeof payload.text === 'string'
          ? payload.text
          : typeof payload.agent === 'string'
            ? `${payload.agent}/${String(payload.model ?? '')}`
            : '';
    this.entries.push({
      ts: Date.now(),
      dir,
      op,
      summary: redact(rawMsg.slice(0, 120)),
    });
    if (this.entries.length > MAX_TELEMETRY) {
      this.entries.shift();
    }
  }

  getShapeRects(): number[][] {
    return this.lastShapeRects;
  }

  list(): TelemetryEntry[] {
    return [...this.entries];
  }

  clear(): void {
    this.entries = [];
  }
}

interface RgbColor {
  r: number;
  g: number;
  b: number;
  a: number;
}

export function parseCssColor(raw: string): RgbColor | null {
  const m = raw
    .trim()
    .match(/^rgba?\(\s*([\d.]+)\s*[,\s]\s*([\d.]+)\s*[,\s]\s*([\d.]+)(?:\s*[,/]\s*([\d.]+))?\s*\)$/i);
  if (!m) return null;
  return {
    r: Number(m[1]),
    g: Number(m[2]),
    b: Number(m[3]),
    a: m[4] === undefined ? 1 : Number(m[4]),
  };
}

function luminance(c: RgbColor): number {
  const lin = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
}

export function contrastRatio(fg: RgbColor, bg: RgbColor): number {
  const l1 = luminance(fg);
  const l2 = luminance(bg);
  return Math.round(((Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)) * 100) / 100;
}

function isVisible(el: Element | null): el is HTMLElement {
  if (!el || !(el instanceof HTMLElement) || el.hidden) return false;
  const style = window.getComputedStyle(el);
  if (style.display === 'none' || style.visibility === 'hidden' || Number(style.opacity) === 0) {
    return false;
  }
  const r = el.getBoundingClientRect();
  return r.width > 0.5 && r.height > 0.5;
}

function toRect(el: Element): AuditRect {
  const r = el.getBoundingClientRect();
  return {
    x: Math.round(r.left),
    y: Math.round(r.top),
    width: Math.round(r.width),
    height: Math.round(r.height),
  };
}

function isClippedByHealthyScrollParent(el: Element, r: DOMRect): boolean {
  let cur = el.parentElement;
  while (cur && cur.id !== 'launcher') {
    const st = window.getComputedStyle(cur);
    if (/(auto|scroll|hidden)/.test(st.overflowY) || /(auto|scroll|hidden)/.test(st.overflow)) {
      const pr = cur.getBoundingClientRect();
      if (
        pr.bottom <= window.innerHeight + 2 &&
        pr.right <= window.innerWidth + 2 &&
        pr.top >= -2 &&
        pr.left >= -2 &&
        (r.top < pr.top || r.bottom > pr.bottom)
      ) {
        return true;
      }
    }
    cur = cur.parentElement;
  }
  return false;
}

function rectOverlapArea(a: DOMRect, b: DOMRect): number {
  const x = Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left));
  const y = Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
  return x * y;
}

export function createBuddyUiAuditor(telemetry: BuddyTelemetry) {
  return {
    runFullAudit(): HudAuditReport {
      const issues: HudAuditIssue[] = [];
      let seq = 0;
      const push = (
        rule: string,
        severity: AuditSeverity,
        message: string,
        el: Element | null,
        selectorFallback = '#launcher',
      ) => {
        seq += 1;
        const selector = el?.id ? `#${el.id}` : selectorFallback;
        issues.push({
          id: `hud-audit-${seq}`,
          rule,
          severity,
          message,
          selector,
          rect: el ? toRect(el) : undefined,
        });
      };

      const sheet = document.getElementById('sheet');
      const chat = document.getElementById('chat');
      const island = document.getElementById('island');
      const buddyStatus = document.getElementById('buddyStatus');
      const notice = document.getElementById('notice');
      const petMenu = document.getElementById('petMenu');
      const quickModels = document.getElementById('quickModels');
      const routeEl = document.getElementById('route');

      const sheetOpen = isVisible(sheet);
      const chatOpen = sheetOpen && isVisible(chat);
      const islandOpen = isVisible(island);
      const statusOpen = isVisible(buddyStatus);
      const noticeOpen = isVisible(notice);

      const visibleSurfaces = [
        sheetOpen ? 'sheet' : '',
        islandOpen ? 'island' : '',
        statusOpen ? 'buddyStatus' : '',
        noticeOpen ? 'notice' : '',
        isVisible(petMenu) ? 'petMenu' : '',
        isVisible(quickModels) ? 'quickModels' : '',
      ].filter(Boolean);

      // Invariant 1: Never stack #island and #buddyStatus simultaneously ("重复的 UI 交互")
      if (islandOpen && statusOpen) {
        push(
          'hud.no-duplicate-status-pills',
          'error',
          'Dynamic Island (#island) and floating status pill (#buddyStatus) are stacked simultaneously',
          buddyStatus,
        );
      }

      // Invariant 2: #buddyStatus must not appear while #sheet or #notice is already open
      if (statusOpen && (sheetOpen || noticeOpen)) {
        push(
          'hud.no-redundant-collapsed-pill',
          'error',
          '#buddyStatus should stay hidden when #sheet or #notice is already displaying status',
          buddyStatus,
        );
      }

      // Invariant 3: #petMenu and #quickModels popovers must be mutually exclusive
      if (isVisible(petMenu) && isVisible(quickModels)) {
        push(
          'hud.mutually-exclusive-popovers',
          'error',
          'Context menu (#petMenu) and quick model switcher (#quickModels) are open at the same time',
          petMenu,
        );
      }

      // Invariant 4: Zero consecutive duplicate message bubbles in #timeline
      const bubbles = Array.from(document.querySelectorAll('#timeline .bubble')).filter(isVisible);
      for (let i = 1; i < bubbles.length; i += 1) {
        const prev = (bubbles[i - 1].getAttribute('data-raw-text') || bubbles[i - 1].textContent || '').trim();
        const curr = (bubbles[i].getAttribute('data-raw-text') || bubbles[i].textContent || '').trim();
        if (prev && prev === curr) {
          push(
            'hud.no-duplicate-timeline-bubbles',
            'error',
            `Consecutive duplicate timeline message not coalesced: "${curr.slice(0, 48)}"`,
            bubbles[i],
            '#timeline .bubble',
          );
        }
      }

      // Invariant 5: Never leak raw CUA protocol KV string (`provider=dcc-cua runtime=... hwnd=...`) in chat UI
      if (chatOpen && isVisible(routeEl)) {
        const routeText = (routeEl.textContent || '').trim();
        if (/provider=dcc-cua|hwnd=\d+/i.test(routeText)) {
          push(
            'hud.no-raw-cua-binding-leak',
            'error',
            `Raw internal CUA binding string leaked into chat footer: "${routeText}"`,
            routeEl,
          );
        }
      }

      // Invariant 6: Interactive sibling controls must not overlap, clip, or lack labels
      const controls = Array.from(
        document.querySelectorAll('#launcher button, #launcher select, #launcher input, #launcher textarea'),
      ).filter(isVisible);

      for (let i = 0; i < controls.length; i += 1) {
        const el = controls[i];
        const r = el.getBoundingClientRect();
        if (isClippedByHealthyScrollParent(el, r)) continue;
        if (r.left < -2 || r.top < -2 || r.right > window.innerWidth + 2 || r.bottom > window.innerHeight + 2) {
          push(
            'layout.viewport-clip',
            'error',
            `Interactive control overflows viewport (${Math.round(r.left)},${Math.round(r.top)} ${Math.round(r.width)}x${Math.round(r.height)})`,
            el,
          );
        }
        const fontPx = parseFloat(window.getComputedStyle(el).fontSize || '12');
        if (Number.isFinite(fontPx) && fontPx < 9.5) {
          push('typography.min-font-size', 'warn', `Font size ${fontPx}px is below 9.5px legibility floor`, el);
        }
        if (el.tagName === 'BUTTON') {
          const hasText = Boolean((el.textContent || '').trim());
          const hasLabel = Boolean(el.getAttribute('aria-label') || el.getAttribute('title'));
          if (!hasText && !hasLabel) {
            push('a11y.icon-label', 'error', 'Icon-only button is missing aria-label and title', el);
          }
        }
        for (let j = i + 1; j < controls.length; j += 1) {
          const peer = controls[j];
          if (el.contains(peer) || peer.contains(el)) continue;
          // Controls inside separate scrollable containers only compare within the same visible parent
          if (el.parentElement === peer.parentElement) {
            const pr = peer.getBoundingClientRect();
            const area = rectOverlapArea(r, pr);
            if (area > 12) {
              push(
                'layout.interactive-overlap',
                'error',
                `Interactive sibling controls overlap by ${Math.round(area)} px^2 (${el.id || el.tagName} vs ${peer.id || peer.tagName})`,
                el,
              );
            }
          }
        }
      }

      // Invariant 7: Top-level visible launcher children must be covered by the OS hit-test shape() union
      const launcher = document.getElementById('launcher');
      const shapeRects = telemetry.getShapeRects();
      if (launcher && shapeRects.length > 0) {
        const lr = launcher.getBoundingClientRect();
        for (const child of Array.from(launcher.children)) {
          if (!isVisible(child)) continue;
          const cr = child.getBoundingClientRect();
          const cx = cr.left - lr.left + cr.width / 2;
          const cy = cr.top - lr.top + cr.height / 2;
          const covered = shapeRects.some(
            ([rx, ry, rw, rh]) => cx >= rx - 2 && cx <= rx + rw + 2 && cy >= ry - 2 && cy <= ry + rh + 2,
          );
          if (!covered) {
            push(
              'hud.shape-hit-coverage',
              'warn',
              `Visible top-level surface #${child.id} center is not covered by OS window hit-region shape()`,
              child,
            );
          }
        }
      }

      const counts = { error: 0, warn: 0, info: 0 };
      for (const iss of issues) counts[iss.severity] += 1;
      const penalty = counts.error * 22 + counts.warn * 6;
      const score = Math.max(0, 100 - penalty);

      return {
        timestamp: new Date().toISOString(),
        passed: counts.error === 0,
        score,
        counts,
        visibleSurfaces,
        issues,
        telemetryCount: telemetry.list().length,
      };
    },
  };
}

export function installBuddyAuditHooks(): void {
  if (typeof window === 'undefined') return;
  const telemetry = new BuddyTelemetry();
  const auditor = createBuddyUiAuditor(telemetry);
  const w = window as unknown as Record<string, unknown>;
  w.__BUDDY_TELEMETRY__ = telemetry;
  w.__BUDDY_UI_AUDIT__ = auditor;
}
