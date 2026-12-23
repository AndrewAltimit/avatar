/* Report export + comparison shared by the inspector and the project checker. No DOM building
 * here: everything takes the wasm JSON and returns strings or plain data. */

const RANK_ORDER = ['Excellent', 'Good', 'Medium', 'Poor', 'VeryPoor'];
const RANK_LABEL = { Excellent: 'Excellent', Good: 'Good', Medium: 'Medium', Poor: 'Poor', VeryPoor: 'Very Poor' };
const SEVERITY = { Error: 'error', Warn: 'warning', Info: 'note' };
/** Longer lists per rule are cut, so a report still fits in an issue or a chat message. */
const MAX_PER_RULE = 20;

const label = rank => RANK_LABEL[rank] || 'not ranked';
/** Escape Markdown. An underscore inside a word (`vrc.v_aa`) is plain text already. */
const esc = s => String(s).replace(/[\\`*<>|[\]]|(?<!\w)_|_(?!\w)/g, '\\$&').replace(/\s+/g, ' ');
/** Inline code, fenced with more backticks than the text itself contains. */
const code = s => {
  const text = String(s).replace(/\s+/g, ' ');
  const fence = '`'.repeat(1 + Math.max(0, ...(text.match(/`+/g) || []).map(m => m.length)));
  return fence.length > 1 ? `${fence} ${text} ${fence}` : fence + text + fence;
};
const count = (n, word) => `${n} ${word}${n === 1 ? '' : 's'}`;

export function metricValue(name, v) {
  return name === 'Texture Memory' ? `${(v / 1048576).toFixed(1)} MB` : v.toLocaleString();
}
const bothValues = m => m.value === m.android_value ? metricValue(m.name, m.value)
  : `${metricValue(m.name, m.value)} / ${metricValue(m.name, m.android_value)}`;

function perfMarkdown(perf) {
  // Excellent on both platforms needs no attention: leave those rows out.
  const rows = perf.stats.filter(m => [m.pc, m.android].some(r => RANK_ORDER.indexOf(r) > 0))
    .sort((a, b) => Math.max(...[b.pc, b.android].map(r => RANK_ORDER.indexOf(r)))
      - Math.max(...[a.pc, a.android].map(r => RANK_ORDER.indexOf(r))));
  const out = [`PC: **${label(perf.pc_overall)}**, Android: **${label(perf.android_overall)}**`, ''];
  if (rows.length) {
    out.push('| Metric | Value | PC | Android |', '|---|---|---|---|',
      ...rows.map(m => `| ${m.name} | ${bothValues(m)} | ${label(m.pc)} | ${label(m.android)} |`), '');
  }
  if (rows.length < perf.stats.length) out.push(`${rows.length ? 'Every other' : 'Every'} measured metric is Excellent.`, '');
  if (perf.not_evaluated?.length) out.push(`Not measured: ${esc(perf.not_evaluated.join(', '))}.`, '');
  return out;
}

export function projectMarkdown(report) {
  const { lint, avatars } = report;
  const out = [`# Project check: ${esc(lint.project_root)}`, '',
    `Unity ${lint.unity_version || 'version unknown'}, avatar SDK ${lint.avatar_sdk_version || 'version unknown'}. `
    + `${count(report.errors, 'error')}, ${count(report.warnings, 'warning')}.`, '', '## Problems', ''];
  const groups = new Map();
  for (const d of lint.diagnostics) {
    const key = d.code + d.severity;
    if (!groups.has(key)) groups.set(key, []);
    groups.get(key).push(d);
  }
  const order = Object.keys(SEVERITY);
  const sorted = [...groups.values()].sort(([a], [b]) =>
    order.indexOf(a.severity) - order.indexOf(b.severity) || a.code.localeCompare(b.code));
  if (!sorted.length) out.push('None found.', '');
  for (const items of sorted) {
    out.push(`### ${items[0].code} (${count(items.length, SEVERITY[items[0].severity])})`, '');
    for (const d of items.slice(0, MAX_PER_RULE)) {
      out.push(`- ${esc(d.message)}${d.file ? ` (${code(d.file)})` : ''}`);
      if (d.hint) out.push(`  - ${esc(d.hint)}`);
    }
    if (items.length > MAX_PER_RULE) out.push(`- and ${items.length - MAX_PER_RULE} more`);
    out.push('');
  }
  out.push('## Performance rank', '');
  if (!avatars.length) out.push('No avatar found.', '');
  for (const a of avatars) out.push(`### ${esc(a.source)}`, '', ...perfMarkdown(a));
  return out.join('\n');
}

/** `issues`: the inspector's list as `{ sev, title, text }`. */
export function avatarMarkdown(name, report, issues) {
  const words = { error: 'Error', warn: 'Warning', info: 'Note' };
  return [`# Avatar check: ${esc(name)}`, '',
    `Humanoid rig: **${report.armature.missing_required.length ? 'not ready' : 'ready'}**`, '',
    '## Issues', '',
    ...(issues.length ? issues.map(i => `- **${words[i.sev]}: ${esc(i.title)}.** ${esc(i.text)}`) : ['None found.']), '',
    '## Performance rank', '', ...perfMarkdown(report.stats)].join('\n');
}

export const isProjectReport = r =>
  Array.isArray(r?.lint?.diagnostics) && r.lint.diagnostics.every(d => d?.severity in SEVERITY && d.code)
  && Array.isArray(r?.avatars) && r.avatars.every(a => Array.isArray(a?.stats));

/** What changed from `before` to `after` (two project reports): problems that went away or
 *  appeared, and per avatar the metrics whose value or rank moved. */
export function compareProjects(before, after) {
  const key = d => [d.code, d.severity, d.file || '', d.message].join('\n');
  // A multiset difference: the same finding can be reported more than once.
  const minus = (a, b) => {
    const left = new Map();
    for (const d of b) left.set(key(d), (left.get(key(d)) || 0) + 1);
    return a.filter(d => {
      const n = left.get(key(d)) || 0;
      if (n) left.set(key(d), n - 1);
      return !n;
    });
  };
  // Avatars can share a label, so the second of a name goes with the second on the other side.
  const numbered = list => {
    const seen = new Map();
    return list.map(a => {
      const n = seen.get(a.source) || 0;
      seen.set(a.source, n + 1);
      return [`${n}\n${a.source}`, a];
    });
  };
  const old = new Map(numbered(before.avatars));
  // One avatar on each side is the same avatar even if its file was renamed.
  const single = before.avatars.length === 1 && after.avatars.length === 1 ? before.avatars[0] : null;
  const avatars = numbered(after.avatars).map(([id, a]) => {
    const was = old.get(id) || single;
    if (!was) return { source: a.source, added: true, metrics: [] };
    const metrics = a.stats.flatMap(m => {
      const w = was.stats.find(x => x.name === m.name);
      if (!w || (w.value === m.value && w.android_value === m.android_value && w.pc === m.pc && w.android === m.android)) return [];
      return [{ name: m.name, before: w, after: m, from: bothValues(w), to: bothValues(m),
        better: m.value + m.android_value < w.value + w.android_value }];
    });
    return { source: a.source, before: was, after: a, metrics };
  });
  const now = new Set(numbered(after.avatars).map(([id]) => id));
  return {
    fixed: minus(before.lint.diagnostics, after.lint.diagnostics),
    added: minus(after.lint.diagnostics, before.lint.diagnostics),
    avatars,
    removedAvatars: single ? [] : numbered(before.avatars).filter(([id]) => !now.has(id)).map(([, a]) => a.source),
  };
}

export function saveFile(name, text, type) {
  const url = URL.createObjectURL(new Blob([text], { type }));
  const a = document.createElement('a');
  a.href = url; a.download = name;
  document.body.append(a); a.click(); a.remove();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

/** Copy `text`, or save it as `name` where the clipboard is refused. Resolves to what happened. */
export async function copyOrSave(text, name) {
  try {
    await navigator.clipboard.writeText(text);
    return 'Copied the report as Markdown.';
  } catch (e) {
    saveFile(name, text, 'text/markdown');
    return `The clipboard is not available, so the report was saved as ${name}.`;
  }
}
