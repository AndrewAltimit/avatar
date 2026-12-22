/* The Project checker page: drop a .unitypackage or a Unity project folder, get the CLI's
 * `avatar lint` + `avatar stats` reports. File reading and analysis happen in project-worker.js. */

const V = (() => { try { return new URL(import.meta.url).search || ''; } catch (e) { return ''; } })();
const $ = id => document.getElementById(id);

function h(tag, attrs, ...children) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v == null || v === false) continue;
    if (k === 'class') el.className = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else el.setAttribute(k, v === true ? '' : v);
  }
  el.append(...children.flat(Infinity).filter(c => c != null && c !== false));
  return el;
}
const fmt = n => n.toLocaleString();
const plural = (n, word) => `${fmt(n)} ${word}${n === 1 ? '' : 's'}`;

// ---------------------------------------------------------------------------
// Which dropped files the rules can use. Everything else is never read.
// ---------------------------------------------------------------------------

/** Unity's caches and builds, which sit beside Assets/ and Packages/. Inside those, the names are ordinary folders. */
const SKIP_DIRS = new Set(['Library', 'Temp', 'Logs', 'obj', 'Build', 'Builds', 'UserSettings', '.git', '.vs']);
const WANTED = /\.(meta|asset|prefab|unity|controller|anim|mat|shader|fbx|png|jpe?g|psd|tga|bmp|tiff?|exr)$/i;
/** Text-serialized assets this large are baked data (lighting, terrain, meshes), not avatar setup. */
const MAX_ASSET_BYTES = 64 * 1024 * 1024;

const skipped = segments => {
  const root = segments.findIndex(s => s === 'Assets' || s === 'Packages');
  return segments.slice(0, root < 0 ? undefined : root).some(s => SKIP_DIRS.has(s));
};

function wanted(path, size) {
  // A package inside a project folder is a file someone kept there, not part of the project.
  if (/\.unitypackage$/i.test(path)) return !path.includes('/');
  if (skipped(path.split('/'))) return false;
  if (/(^|\/)(vpm-manifest\.json|ProjectVersion\.txt)$/.test(path)) return true;
  return WANTED.test(path) && !(/\.asset$/i.test(path) && size > MAX_ASSET_BYTES);
}

/** Files in a drop, descending into folders but never into Unity's caches. */
async function collectDropped(dt) {
  // Entries must be taken synchronously: the DataTransfer is emptied after the first await.
  const entries = [...dt.items].map(it => it.webkitGetAsEntry?.()).filter(Boolean);
  const out = [];
  const walk = async (entry, prefix) => {
    const path = prefix + entry.name;
    if (entry.isFile) {
      const file = await new Promise((ok, err) => entry.file(ok, err)).catch(() => null);
      if (file && wanted(path, file.size)) out.push({ path, file });
    } else if (!skipped(path.split('/'))) {
      const reader = entry.createReader();
      for (;;) {
        const batch = await new Promise((ok, err) => reader.readEntries(ok, err)).catch(() => []);
        if (!batch.length) break;
        await Promise.all(batch.map(e => walk(e, path + '/')));
      }
    }
  };
  for (const e of entries) await walk(e, '');
  return out;
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

const SEVERITY = {
  Error: { label: 'error', icon: '✕', cls: 'an-sev-error', order: 0 },
  Warn: { label: 'warning', icon: '!', cls: 'an-sev-warn', order: 1 },
  Info: { label: 'note', icon: 'i', cls: 'an-sev-info', order: 2 },
};
const RANKS = {
  Excellent: ['Excellent', 'rank-excellent'], Good: ['Good', 'rank-good'], Medium: ['Medium', 'rank-medium'],
  Poor: ['Poor', 'rank-poor'], VeryPoor: ['Very Poor', 'rank-verypoor'],
};
const RANK_ORDER = Object.keys(RANKS);
const rankBadge = rank => {
  const [label, cls] = RANKS[rank] || ['not ranked', 'rank-na'];
  return h('span', { class: 'rank-badge ' + cls }, label);
};
const chip = (label, value) => h('div', { class: 'an-chip' },
  h('div', { class: 'an-chip-value' }, value), h('div', { class: 'an-chip-label' }, label));

/** Diagnostics grouped by rule, worst severity first: one mistake often repeats over many files. */
function groupByRule(diagnostics) {
  const groups = new Map();
  for (const d of diagnostics) {
    const key = d.code + d.severity;
    if (!groups.has(key)) groups.set(key, { code: d.code, severity: d.severity, items: [] });
    groups.get(key).items.push(d);
  }
  return [...groups.values()].sort((a, b) =>
    SEVERITY[a.severity].order - SEVERITY[b.severity].order || a.code.localeCompare(b.code));
}

function renderRule(group) {
  const sev = SEVERITY[group.severity];
  // A hint shared by the whole group is said once; per-item hints stay with their item.
  const hints = new Set(group.items.map(d => d.hint || ''));
  const shared = hints.size === 1 ? group.items[0].hint : null;
  const SHOWN = 8;
  const row = d => h('li', {}, d.message,
    d.file && h('code', { class: 'pc-file' }, d.file),
    !shared && d.hint && h('div', { class: 'pc-hint' }, d.hint));
  const list = h('ul', { class: 'pc-items' }, group.items.slice(0, SHOWN).map(row));
  const rest = group.items.slice(SHOWN);
  return h('li', { class: 'an-issue-item ' + sev.cls },
    h('span', { class: 'an-issue-icon', 'aria-hidden': 'true' }, sev.icon),
    h('div', {},
      h('div', { class: 'pc-rule-head' },
        h('a', { href: `reference/sdk3-lint-rules.html#${group.code.toLowerCase()}` }, group.code),
        h('span', { class: 'an-fineprint' }, plural(group.items.length, sev.label))),
      list,
      rest.length > 0 && h('button', { type: 'button', class: 'an-btn an-btn-small',
        onclick: e => { list.append(...rest.map(row)); e.target.remove(); } }, `Show ${fmt(rest.length)} more`),
      shared && h('div', { class: 'pc-hint' }, shared)));
}

function renderDiagnostics(lint) {
  const all = lint.diagnostics;
  if (!all.length) return h('p', { class: 'an-allclear' }, '✓ No problems found.');
  const counts = { Error: 0, Warn: 0, Info: 0 };
  for (const d of all) counts[d.severity]++;
  const on = new Set(Object.keys(counts));
  const list = h('ul', { class: 'an-issues' });
  const search = h('input', { type: 'search', placeholder: 'Filter by rule, file or text', 'aria-label': 'Filter problems' });
  const summary = h('p', { class: 'an-fineprint', role: 'status' });
  const draw = () => {
    const q = search.value.trim().toLowerCase();
    const shown = all.filter(d => on.has(d.severity)
      && (!q || `${d.code} ${d.message} ${d.file || ''}`.toLowerCase().includes(q)));
    list.replaceChildren(...groupByRule(shown).map(renderRule));
    summary.textContent = shown.length === all.length ? '' : `Showing ${fmt(shown.length)} of ${fmt(all.length)}`;
  };
  const toggles = Object.keys(counts).filter(s => counts[s]).map(s => h('button', {
    type: 'button', class: `an-btn an-btn-small pc-toggle ${SEVERITY[s].cls}`, 'aria-pressed': 'true',
    onclick: e => {
      on.has(s) ? on.delete(s) : on.add(s);
      e.currentTarget.setAttribute('aria-pressed', String(on.has(s)));
      draw();
    },
  }, plural(counts[s], SEVERITY[s].label)));
  search.addEventListener('input', draw);
  draw();
  return h('div', {}, h('div', { class: 'an-tree-toolbar' }, toggles, search), summary, list);
}

function renderAvatar(avatar, open) {
  const worst = m => Math.max(RANK_ORDER.indexOf(m.pc), RANK_ORDER.indexOf(m.android));
  const value = (m, v) => m.name === 'Texture Memory' ? `${(v / 1048576).toFixed(1)} MB` : fmt(v);
  const rows = [...avatar.stats].sort((a, b) => worst(b) - worst(a));
  return h('details', { class: 'pc-avatar', open },
    h('summary', {}, h('span', { class: 'pc-avatar-name' }, avatar.source),
      h('span', {}, 'PC ', rankBadge(avatar.pc_overall)), h('span', {}, 'Android ', rankBadge(avatar.android_overall))),
    h('div', { class: 'table-wrap' }, h('table', {},
      h('thead', {}, h('tr', {}, ['Metric', 'Value', 'PC', 'Android'].map(t => h('th', {}, t)))),
      h('tbody', {}, rows.map(m => h('tr', {},
        h('td', {}, m.name),
        h('td', { class: 'an-num' }, m.value === m.android_value
          ? value(m, m.value) : `${value(m, m.value)} / ${value(m, m.android_value)}`),
        h('td', {}, rankBadge(m.pc)), h('td', {}, rankBadge(m.android))))))),
    avatar.not_evaluated.length > 0 && h('p', { class: 'an-fineprint' },
      'Not measured, and could lower the in-game rank: ' + avatar.not_evaluated.join(', ') + '.'));
}

function renderReport(r) {
  const { lint, avatars } = r;
  return [
    h('div', { class: 'an-chip-row' },
      chip('errors', fmt(r.errors)), chip('warnings', fmt(r.warnings)),
      chip(avatars.length === 1 ? 'avatar' : 'avatars', fmt(avatars.length)),
      chip('controllers', fmt(lint.controllers)), chip('clips', fmt(lint.clips)), chip('files read', fmt(r.files))),
    h('p', { class: 'an-fineprint' }, `Unity ${lint.unity_version || 'version unknown'} · avatar SDK ${lint.avatar_sdk_version || 'version unknown'}`),
    r.skipped_unsafe.length > 0 && h('div', { class: 'notice warn' },
      h('div', { class: 'notice-title' }, 'Unsafe paths ignored'),
      `${plural(r.skipped_unsafe.length, 'path')} in this package would be written outside the project: `,
      r.skipped_unsafe.slice(0, 5).join(', ')),
    h('h3', {}, 'Problems'), renderDiagnostics(lint),
    h('h3', {}, 'Performance rank'),
    avatars.length ? avatars.map((a, i) => renderAvatar(a, i === 0))
      : h('p', { class: 'an-fineprint' }, 'No VRC Avatar Descriptor found in any prefab or scene, so there is no avatar to rank.'),
  ].flat().filter(Boolean);
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

function boot() {
  document.body.classList.add('an-page');
  const drop = $('pc-drop'), status = $('pc-status'), results = $('pc-results'), download = $('pc-download');
  let worker = null, report = null, latest = 0;

  function run(job, label) {
    latest++;
    worker?.terminate();  // A newer drop replaces a check still in progress.
    results.replaceChildren();
    download.hidden = true;
    report = null;
    const current = worker = new Worker(new URL('./project-worker.js' + V, import.meta.url), { type: 'module' });
    const finish = text => { status.textContent = text; results.removeAttribute('aria-busy'); current.terminate(); };
    results.setAttribute('aria-busy', 'true');
    current.onmessage = ({ data }) => {
      if (current !== worker) return;
      if (data.progress) { status.textContent = data.progress; return; }
      if (data.error) { finish('Could not check this: ' + data.error); return; }
      report = data.report;
      results.replaceChildren(...renderReport(report));
      download.hidden = false;
      finish(`Checked ${label}.`);
    };
    current.onerror = () => finish('The checker failed to load or ran out of memory. For a local preview, build the '
      + 'wasm bundle first (see site/README.md) and serve over http.');
    current.postMessage({ ...job, label });
  }

  function check(files) {
    if (!files.length) { status.textContent = 'No .unitypackage or Unity project files in that drop.'; return; }
    const packages = files.filter(f => /\.unitypackage$/i.test(f.path));
    run({ files }, (packages[0] || files[0]).path.split('/')[0]);
  }
  const fromInput = input => {
    const files = [...input.files].map(file => ({ file, path: file.webkitRelativePath || file.name }));
    input.value = '';
    check(files.filter(f => wanted(f.path, f.file.size)));
  };

  $('pc-file').addEventListener('change', e => fromInput(e.target));
  $('pc-dir').addEventListener('change', e => fromInput(e.target));
  $('pc-pick-dir').addEventListener('click', () => $('pc-dir').click());
  $('pc-sample').addEventListener('click', () => run({ sample: true }, 'the sample project'));
  drop.addEventListener('click', () => $('pc-file').click());
  drop.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); $('pc-file').click(); } });
  for (const type of ['dragenter', 'dragover']) drop.addEventListener(type, e => { e.preventDefault(); drop.classList.add('an-over'); });
  drop.addEventListener('dragleave', () => drop.classList.remove('an-over'));
  drop.addEventListener('drop', async e => {
    e.preventDefault();
    drop.classList.remove('an-over');
    status.textContent = 'Listing files…';
    const mine = ++latest;
    const files = await collectDropped(e.dataTransfer);
    if (mine === latest) check(files);  // Otherwise something newer was dropped or picked meanwhile.
  });
  download.addEventListener('click', () => {
    const url = URL.createObjectURL(new Blob([JSON.stringify(report, null, 2)], { type: 'application/json' }));
    h('a', { href: url, download: 'avatar-project-report.json' }).click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  });
}

boot();
