/* main.js - site interactions: scroll-spy, copy buttons, search, tabs,
 * the architecture diagram's hover highlighting.
 * Loaded AFTER layout.js, so the DOM injected by injectLayout() is in place.
 */

(function () {
  'use strict';

  /* The generator's ?v= stamp, reused for the search index so a deploy never serves a stale one. */
  const VERSION = document.currentScript?.src.match(/\?.*$/)?.[0] || '';

  /* ---------- TOC rail scroll-spy ---------- */
  function setupTocSpy() {
    const links = Array.from(document.querySelectorAll('.toc-list a'));
    if (!links.length || !('IntersectionObserver' in window)) return;
    const map = new Map();
    links.forEach(a => {
      const id = a.dataset.target;
      const el = id && document.getElementById(id);
      if (el) map.set(el, a);
    });
    if (!map.size) return;
    let active = null;
    const setActive = (a) => {
      if (active === a) return;
      links.forEach(l => l.classList.remove('active'));
      if (a) a.classList.add('active');
      active = a;
    };
    const visible = new Set();
    const io = new IntersectionObserver(entries => {
      entries.forEach(e => {
        if (e.isIntersecting) visible.add(e.target);
        else visible.delete(e.target);
      });
      /* Pick the topmost visible heading */
      const top = Array.from(visible).sort((a, b) =>
        a.getBoundingClientRect().top - b.getBoundingClientRect().top
      )[0];
      if (top) setActive(map.get(top));
    }, { rootMargin: '-15% 0px -75% 0px', threshold: 0 });
    map.forEach((_, el) => io.observe(el));
  }

  /* ---------- Copy-to-clipboard on code blocks ---------- */
  function attachCopyButton(host, getText) {
    if (host.querySelector('.copy-btn')) return;
    const btn = document.createElement('button');
    btn.className = 'copy-btn';
    btn.type = 'button';
    btn.textContent = 'copy';
    btn.setAttribute('aria-live', 'polite');
    btn.addEventListener('click', () => {
      const text = getText();
      const ok = () => {
        btn.textContent = 'copied';
        setTimeout(() => { btn.textContent = 'copy'; }, 1500);
      };
      if (navigator.clipboard?.writeText) {
        navigator.clipboard.writeText(text).then(ok).catch(() => { btn.textContent = 'err'; });
      } else {
        const ta = document.createElement('textarea');
        ta.value = text;
        document.body.appendChild(ta);
        ta.select();
        try { document.execCommand('copy'); ok(); } catch (e) { btn.textContent = 'err'; }
        document.body.removeChild(ta);
      }
    });
    host.appendChild(btn);
  }

  function setupCopyButtons() {
    document.querySelectorAll('pre').forEach(pre => {
      attachCopyButton(pre, () => (pre.querySelector('code') || pre).textContent);
    });
    /* Native-CLI command blocks: copy just the command text. */
    document.querySelectorAll('.cli').forEach(cli => {
      attachCopyButton(cli, () => (cli.querySelector('code') || cli).textContent.trim());
    });
  }

  /* ---------- Search ---------- */
  function setupSearch() {
    const overlay = document.getElementById('search-overlay');
    const input = document.getElementById('search-input');
    const results = document.getElementById('search-results');
    const closeBtn = overlay && overlay.querySelector('.search-close');
    if (!overlay || !input || !results) return;
    const depth = parseInt(overlay.dataset.depth || '0', 10);

    let index = null;
    let activeIdx = 0;
    let currentMatches = [];

    const fetchIndex = () => {
      if (index) return Promise.resolve(index);
      const v = VERSION;
      const url = '../'.repeat(depth) + 'search-index.json' + v;
      return fetch(url).then(r => r.ok ? r.json() : []).then(data => {
        index = data || [];
        return index;
      }).catch(() => { index = []; return index; });
    };

    const escapeHtml = s => s.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
    const escapeRe = s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');

    /* Marks every query word; escapes the pieces, so matching never sees markup. */
    const highlight = (text, words) => {
      if (!words.length) return escapeHtml(text);
      const re = new RegExp('(' + words.map(escapeRe).join('|') + ')', 'ig');
      return text.split(re).map((part, i) => i % 2 ? '<mark>' + escapeHtml(part) + '</mark>' : escapeHtml(part)).join('');
    };

    /* Every word must appear somewhere in the entry; title matches weigh most. */
    const score = (entry, words) => {
      const title = (entry.title || '').toLowerCase();
      const section = (entry.section || '').toLowerCase();
      const snippet = (entry.snippet || '').toLowerCase();
      const phrase = words.join(' ');
      let total = title === phrase ? 100 : title.startsWith(phrase) ? 50 : 0;
      for (const w of words) {
        const s = (title.includes(w) ? 30 : 0) + (section.includes(w) ? 20 : 0) + (snippet.includes(w) ? 10 : 0);
        if (!s) return 0;
        total += s;
      }
      return total;
    };

    const render = (q) => {
      results.innerHTML = '';
      const all = index || [];
      const words = q.toLowerCase().split(/\s+/).filter(Boolean);
      if (!words.length) {
        currentMatches = all.slice(0, 30);
      } else {
        currentMatches = all
          .map(e => ({ e, s: score(e, words) }))
          .filter(x => x.s > 0)
          .sort((a, b) => b.s - a.s)
          .slice(0, 30)
          .map(x => x.e);
      }
      if (!currentMatches.length) {
        results.innerHTML = '<li class="search-empty">No matches.</li>';
        input.removeAttribute('aria-activedescendant');
        return;
      }
      currentMatches.forEach((e, i) => {
        const li = document.createElement('li');
        li.id = 'search-result-' + i;
        li.setAttribute('role', 'option');
        const hrefBase = e.href || '#';
        const href = '../'.repeat(depth) + hrefBase + (e.anchor ? '#' + e.anchor : '');
        const a = document.createElement('a');
        a.href = href;
        a.tabIndex = -1;   /* arrow keys move through results; Tab stays on the field and Close */
        a.innerHTML =
          '<div>' +
            (e.section ? '<span class="res-section">' + escapeHtml(e.section) + '</span>' : '') +
            '<span class="res-title">' + highlight(e.title || '', words) + '</span>' +
          '</div>' +
          (e.snippet ? '<div class="res-snippet">' + highlight(e.snippet, words) + '</div>' : '');
        li.appendChild(a);
        results.appendChild(li);
      });
      setActive(0);
      results.scrollTop = 0;
    };

    const setActive = (i) => {
      const items = Array.from(results.querySelectorAll('li[role=option]'));
      if (!items.length) return;
      i = Math.max(0, Math.min(items.length - 1, i));
      items.forEach((li, j) => {
        li.classList.toggle('active', j === i);
        li.setAttribute('aria-selected', String(j === i));
      });
      input.setAttribute('aria-activedescendant', items[i].id);
      items[i].scrollIntoView({ block: 'nearest' });
      activeIdx = i;
    };

    let returnFocus = null;
    const open = () => {
      if (overlay.classList.contains('open')) return;
      returnFocus = document.activeElement;
      overlay.classList.add('open');
      input.value = '';
      input.focus();
      results.innerHTML = '<li class="search-empty">Loading index…</li>';
      fetchIndex().then(() => render(input.value.trim()));   /* may have been typed into meanwhile */
    };
    const close = () => {
      if (!overlay.classList.contains('open')) return;
      overlay.classList.remove('open');
      returnFocus?.focus?.({ preventScroll: true });
    };

    window.openSearch = open;
    window.closeSearch = close;

    if (closeBtn) closeBtn.addEventListener('click', close);

    overlay.addEventListener('click', (e) => {
      if (e.target === overlay) close();
    });

    input.addEventListener('input', () => render(input.value.trim()));

    input.addEventListener('keydown', (e) => {
      if (e.key === 'Escape') { close(); }
      else if (e.key === 'ArrowDown') { e.preventDefault(); setActive(activeIdx + 1); }
      else if (e.key === 'ArrowUp')   { e.preventDefault(); setActive(activeIdx - 1); }
      else if (e.key === 'Enter')     {
        e.preventDefault();
        const items = Array.from(results.querySelectorAll('li a'));
        if (items[activeIdx]) items[activeIdx].click();
      }
    });

    /* A result on this page only scrolls, so the overlay has to get out of the way. */
    results.addEventListener('click', (e) => { if (e.target.closest('a')) close(); });

    /* Keep Tab inside the dialog. */
    overlay.addEventListener('keydown', (e) => {
      if (e.key !== 'Tab') return;
      e.preventDefault();
      (document.activeElement === input && closeBtn ? closeBtn : input).focus();
    });

    document.addEventListener('keydown', (e) => {
      if (overlay.classList.contains('open') && e.key === 'Escape') close();
    });
  }

  /* ---------- Generic tabs (.tabs > .tab[role=tab] + .tab-panel) ----------
   * A tab strip lives in a container with data-tabs; each .tab carries
   * aria-controls="<panel id>". Nothing else to wire up. */
  function setupTabs() {
    document.querySelectorAll('[data-tabs]').forEach(host => {
      const tabs = Array.from(host.querySelectorAll('.tab'));
      if (!tabs.length) return;
      const activate = (tab) => {
        tabs.forEach(t => {
          const on = t === tab;
          t.setAttribute('aria-selected', String(on));
          t.tabIndex = on ? 0 : -1;
          const panel = t.getAttribute('aria-controls') && document.getElementById(t.getAttribute('aria-controls'));
          if (panel) panel.hidden = !on;
        });
      };
      tabs.forEach((t, i) => {
        t.setAttribute('role', 'tab');
        t.addEventListener('click', () => activate(t));
        t.addEventListener('keydown', (e) => {
          if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
            e.preventDefault();
            const n = tabs[(i + (e.key === 'ArrowRight' ? 1 : tabs.length - 1)) % tabs.length];
            activate(n); n.focus();
          }
        });
      });
      activate(tabs.find(t => t.getAttribute('aria-selected') === 'true') || tabs[0]);
    });
  }

  /* ---------- Stack diagram hover (architecture page) ----------
   * Hovering a crate box lights every box + arrow tagged with the same
   * data-key, and dims nothing else (keeps the diagram readable). */
  function setupStackDiagram() {
    const svg = document.querySelector('.stack-figure svg');
    if (!svg) return;
    const all = Array.from(svg.querySelectorAll('[data-key]'));
    const light = (key, on) => all.forEach(el => {
      if (el.dataset.key === key) el.classList.toggle('sd-lit', on);
    });
    svg.querySelectorAll('.sd-crate').forEach(el => {
      const key = el.dataset.key;
      el.addEventListener('mouseenter', () => light(key, true));
      el.addEventListener('mouseleave', () => light(key, false));
      el.addEventListener('focus', () => light(key, true));
      el.addEventListener('blur', () => light(key, false));
    });
  }

  /* ---------- Init ---------- */
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => {
      setupTocSpy();
      setupCopyButtons();
      setupSearch();
      setupTabs();
      setupStackDiagram();
    });
  } else {
    setupTocSpy();
    setupCopyButtons();
    setupSearch();
    setupTabs();
    setupStackDiagram();
  }
})();
