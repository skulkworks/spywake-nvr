import { zonedParts } from '../../ui/timeline/timezone';
import type { Profile, TextOverlay, TextOverlayStyle, Viewing } from './api';

export const TEXT_OVERLAYS = 'viewing.text_overlays';
export const DEFAULT_TEXT_STYLE: TextOverlayStyle = {
  font: 'system', weight: 'regular', size_pct: 3, opacity_pct: 100, color: '#FFFFFF', edge: 'shadow', background: 'none',
};
export const DEFAULT_TEXT_ROWS: readonly TextOverlay[] = [
  { enabled: true, template: '{name}', anchor: 'top_left', margin_pct: 2 },
  { enabled: true, template: '{time}', anchor: 'top_right', margin_pct: 2 },
];
export const DEFAULT_DATE = 'yyyy-MM-dd';
export const DEFAULT_TIME = 'HH:mm:ss';

export type TextConfig = {
  style: TextOverlayStyle; date: string; time: string; zone: string; name: string; rows: readonly TextOverlay[];
};
export function cameraTextConfig(name: string, rows?: readonly TextOverlay[] | null, viewing?: Viewing | null, zone?: string): TextConfig {
  return { name, rows: rows ?? DEFAULT_TEXT_ROWS, style: viewing?.text_overlay_style ?? DEFAULT_TEXT_STYLE,
    date: viewing?.date_pattern ?? DEFAULT_DATE, time: viewing?.time_pattern ?? DEFAULT_TIME, zone: textZone(zone) };
}

export type TextFrame = {
  pts?: number; stream?: Profile; width?: number; height?: number; fps?: number; recorded?: boolean;
};
export type TextSettings = {
  show: boolean;
  cameras: Record<string, { config: TextConfig; recording: readonly Profile[] }>;
};

let settings: TextSettings = { show: false, cameras: {} };
export function setTextSettings(settingsNow: TextSettings) { settings = settingsNow; }
export const cameraText = (id: string, snapshot = false) => settings.show || snapshot ? settings.cameras[id]?.config : undefined;
export const liveRecording = (id: string, stream?: Profile) => !!stream && !!settings.cameras[id]?.recording.includes(stream);

export type TextRun = { text: string; dot?: true };

function cache<K, V>(entries: Map<K, V>, key: K, compute: () => V): V {
  if (entries.has(key)) return entries.get(key) as V;
  const value = compute();
  if (entries.size >= 256) entries.delete(entries.keys().next().value as K);
  entries.set(key, value);
  return value;
}

const patterns = new Map<string, readonly { literal?: string; field?: string }[] | null>();
const field = /^(?:y|yy|yyyy|[ML]{1,4}|d{1,2}|E{3,4}|[Hhms]{1,2}|a|XXX)$/;
export function parsePattern(pattern: string) {
  return cache(patterns, pattern, () => {
    if (!pattern || [...pattern].length > 64 || /[\p{Cc}\p{Zl}\p{Zp}]/u.test(pattern)) return null;
    const chars = [...pattern];
    const parts: { literal?: string; field?: string }[] = [];
    let quoted = false;
    for (let i = 0; i < chars.length;) {
      const ch = chars[i++];
      if (ch === "'") {
        if (chars[i] === "'") { parts.push({ literal: ch }); i++; }
        else quoted = !quoted;
      } else if (!quoted && /\p{Alphabetic}/u.test(ch)) {
        let token = ch;
        while (chars[i] === ch) token += chars[i++];
        if (!field.test(token)) return null;
        parts.push({ field: token });
      } else if (!quoted && (ch === '{' || ch === '}')) return null;
      else parts.push({ literal: ch });
    }
    return quoted ? null : parts;
  });
}

const zones = new Map<string, string>();
export function textZone(zone = 'UTC'): string {
  return cache(zones, zone, () => {
    try { new Intl.DateTimeFormat('en-US', { timeZone: zone }); return zone; }
    catch { return 'UTC'; }
  });
}

const timeParts = new Map<string, ReturnType<typeof zonedParts>>();
const months = 'January February March April May June July August September October November December'.split(' ');
const weekdays = 'Sunday Monday Tuesday Wednesday Thursday Friday Saturday'.split(' ');
const pad = (n: number) => String(n).padStart(2, '0');
function format(pattern: string, pts: number, zone: string): string {
  const sec = Math.floor(pts / 1_000_000);
  const p = cache(timeParts, `${zone}|${sec}`, () => zonedParts(sec * 1_000_000, zone));
  const offset = Math.round((Date.UTC(p.year, p.month - 1, p.day, p.hour, p.minute, p.second) / 1000 - sec) / 60);
  const values: Record<string, string | number> = {
    y: p.year, yy: pad(p.year % 100), yyyy: String(p.year).padStart(4, '0'),
    M: p.month, MM: pad(p.month), MMM: p.monthShort, MMMM: months[p.month - 1],
    d: p.day, dd: pad(p.day), EEE: p.weekday, EEEE: weekdays.find((day) => day.startsWith(p.weekday)) ?? '',
    H: p.hour, HH: pad(p.hour), h: p.hour % 12 || 12, hh: pad(p.hour % 12 || 12),
    m: p.minute, mm: pad(p.minute), s: p.second, ss: pad(p.second), a: p.hour < 12 ? 'AM' : 'PM',
    XXX: offset === 0 ? 'Z' : `${offset > 0 ? '+' : '-'}${pad(Math.floor(Math.abs(offset) / 60))}:${pad(Math.abs(offset) % 60)}`,
  };
  return parsePattern(pattern)?.map((part) => part.literal ?? values[part.field!.replace(/^L+$/, (m) => 'M'.repeat(m.length))]).join('') ?? '';
}

type Part = { literal: string; token?: string; pattern?: string; invalid?: boolean };
const templates = new Map<string, readonly Part[]>();
const tokens = new Set(['name', 'time', 'date', 'stream', 'resolution', 'fps', 'rec']);
export function parseTemplate(template: string) {
  return cache(templates, template, () => {
    const parts: Part[] = [];
    const literal = (text: string, invalid = false) => {
      const tail = parts.at(-1);
      if (tail && !tail.token && !tail.invalid && !invalid) tail.literal += text;
      else parts.push({ literal: text, ...(invalid ? { invalid } : {}) });
    };
    for (let i = 0; i < template.length;) {
      const ch = template[i];
      if ((ch === '{' || ch === '}') && template[i + 1] === ch) { literal(ch); i += 2; continue; }
      if (ch !== '{') { literal(ch); i++; continue; }
      const patterned = /^(?:date|time):/.test(template.slice(i + 1, i + 6));
      let end = i + 1, quoted = false, nested = false;
      for (; end < template.length; end++) {
        const ch = template[end];
        if (patterned && ch === "'") {
          if (template[end + 1] === "'") end++;
          else quoted = !quoted;
        } else if (!quoted && ch === '}') break;
        else if (!quoted && ch === '{') nested = true;
      }
      if (end === template.length) { literal(template.slice(i), true); break; }
      const raw = template.slice(i, end + 1);
      const body = template.slice(i + 1, end);
      const token = patterned ? body.slice(0, 4) : body;
      const pattern = patterned ? body.slice(5) : undefined;
      if (!nested && tokens.has(token) && (pattern === undefined || parsePattern(pattern))) parts.push({ literal: raw, token, pattern });
      else literal(raw, true);
      i = end + 1;
    }
    return parts;
  });
}

export function expandText(template: string, config: TextConfig, frame: TextFrame): TextRun[] {
  const values: Record<string, string> = {
    name: config.name.replace(/[\p{Cc}\p{Zl}\p{Zp}]/gu, ' '),
    stream: frame.stream === 'main' ? 'Main' : frame.stream === 'sub' ? 'Sub' : '',
    resolution: frame.width && frame.height ? `${frame.width}×${frame.height}` : '',
    fps: frame.fps ? String(Math.round(frame.fps * 10) / 10) : '',
  };
  const runs: TextRun[] = [];
  for (const { token, pattern, literal } of parseTemplate(template)) {
    if (token === 'rec') {
      if (frame.recorded) runs.push({ text: '●', dot: true });
      continue;
    }
    const text = token === 'date' || token === 'time'
      ? frame.pts === undefined ? '' : format(pattern ?? config[token], frame.pts, config.zone)
      : token ? values[token] : literal;
    const prior = runs.at(-1);
    if (prior && !prior.dot) prior.text += text;
    else if (text) runs.push({ text });
  }
  return runs;
}
