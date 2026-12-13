// Hoppy send window: draws what Rust says (`hoppy.init`, `hoppy.render`; sendui/mod.rs `View`)
// and reports the user's choices through `window.ipc.postMessage` (validated in Rust:
// `sendui::parse_action`). Text is only ever set with textContent: never HTML from data.
'use strict';

(() => {
  const $ = (id) => document.getElementById(id);
  const root = document.documentElement;
  let view = null;
  let lastScreen = '';

  const send = (msg) => {
    if (window.ipc && typeof window.ipc.postMessage === 'function') {
      window.ipc.postMessage(JSON.stringify(msg));
    }
  };

  const el = (tag, cls, text) => {
    const e = document.createElement(tag);
    if (cls) e.className = cls;
    if (text !== undefined && text !== null) e.textContent = String(text);
    return e;
  };

  // Focus is kept across re-renders by a key (progress updates redraw the panel).
  const keyOf = (e) => (e && e.dataset ? e.dataset.key : undefined);

  const BADGE_ICON = { verified: '✓', encrypted: '🔒', plain: '⚠' };

  function deviceList(v) {
    const list = el('ul', 'devices');
    list.setAttribute('aria-label', v.list_label);
    v.devices.forEach((d, i) => {
      const li = el('li');
      const b = el('button', 'device');
      b.type = 'button';
      b.dataset.key = 'dev:' + i;
      b.setAttribute('aria-label', d.aria);
      b.tabIndex = i === 0 ? 0 : -1;
      const avatar = el('span', 'avatar', d.initial);
      avatar.setAttribute('aria-hidden', 'true');
      const info = el('span', 'info');
      info.append(el('span', 'name', d.name), el('span', 'platform', d.platform));
      const badge = el('span', 'badge badge-' + d.badge);
      badge.append(el('span', 'badge-icon', BADGE_ICON[d.badge] || ''), el('span', 'badge-text', d.badge_label));
      const go = el('span', 'go', '→');
      [info, badge, go].forEach((x) => x.setAttribute('aria-hidden', 'true'));
      b.append(avatar, info, badge, go);
      b.addEventListener('click', () => {
        if (!b.disabled) {
          list.querySelectorAll('button').forEach((x) => { x.disabled = true; });
          b.classList.add('picked');
          send({ t: 'pick', i });
        }
      });
      li.append(b);
      list.append(li);
    });
    // Arrow keys move between the cards (one Tab stop for the whole list).
    list.addEventListener('keydown', (e) => {
      const cards = [...list.querySelectorAll('button.device')];
      const at = cards.indexOf(document.activeElement);
      if (at < 0) return;
      let to = -1;
      if (e.key === 'ArrowDown' || e.key === 'ArrowRight') to = Math.min(cards.length - 1, at + 1);
      else if (e.key === 'ArrowUp' || e.key === 'ArrowLeft') to = Math.max(0, at - 1);
      else if (e.key === 'Home') to = 0;
      else if (e.key === 'End') to = cards.length - 1;
      if (to >= 0) {
        e.preventDefault();
        cards.forEach((c, j) => { c.tabIndex = j === to ? 0 : -1; });
        cards[to].focus();
      }
    });
    return list;
  }

  function progress(v) {
    const wrap = el('div', 'progress');
    const bar = el('div', 'track');
    bar.setAttribute('role', 'progressbar');
    bar.setAttribute('aria-label', v.title);
    bar.setAttribute('aria-valuemin', '0');
    bar.setAttribute('aria-valuemax', '100');
    const fill = el('div', 'fill');
    bar.append(fill);
    wrap.append(bar);
    const pct = v.progress.pct;
    if (pct === null || pct === undefined) {
      wrap.classList.add('indeterminate');
    } else {
      bar.setAttribute('aria-valuenow', String(pct));
      fill.style.width = pct + '%';
      const label = el('span', 'pct', pct + '%');
      label.setAttribute('aria-hidden', 'true');
      wrap.append(label);
    }
    return wrap;
  }

  // Bulleted list (the offered files), "label: value" facts, radio groups, the received
  // message, list rows with one button each: the dialogs of `hoppyw dialog` (dialog.rs).
  function itemList(v) {
    const list = el('ul', 'items');
    if (v.items_label) list.setAttribute('aria-label', v.items_label);
    v.items.forEach((t) => list.append(el('li', null, t)));
    return list;
  }

  function facts(v) {
    const dl = el('dl', 'facts');
    v.facts.forEach((f) => {
      const row = el('div', 'fact');
      row.append(el('dt', null, f.label), el('dd', null, f.value));
      dl.append(row);
    });
    return dl;
  }

  function groups(v) {
    const wrap = el('div', 'groups');
    v.groups.forEach((g, gi) => {
      const set = el('fieldset', 'group');
      set.append(el('legend', null, g.label));
      g.options.forEach((o, oi) => {
        const label = el('label', 'option');
        const box = el('input');
        box.type = 'radio';
        box.name = 'g' + gi;
        box.checked = !!o.on;
        box.dataset.key = 'opt:' + gi + ':' + oi;
        box.addEventListener('change', () => { if (box.checked) send({ t: 'opt', g: gi, v: oi }); });
        const text = el('span', 'option-text');
        text.append(el('span', 'option-label', o.label));
        if (o.hint) text.append(el('span', 'option-hint', o.hint));
        label.append(box, text);
        set.append(label);
      });
      wrap.append(set);
    });
    return wrap;
  }

  // A labelled group of real checkboxes ("Connect an AI…": the apps found, all ticked at
  // first); Rust keeps their state and disables the primary button when none is ticked.
  function picks(p) {
    const set = el('fieldset', 'group picks');
    set.append(el('legend', null, p.label));
    p.items.forEach((o, i) => {
      const label = el('label', 'option');
      const box = el('input');
      box.type = 'checkbox';
      box.checked = !!o.on;
      box.dataset.key = 'pick:' + i;
      box.addEventListener('change', () => send({ t: 'toggle', i, on: box.checked }));
      const text = el('span', 'option-text');
      text.append(el('span', 'option-label', o.label));
      if (o.hint) text.append(el('span', 'option-hint', o.hint));
      label.append(box, text);
      set.append(label);
    });
    return set;
  }

  // The text is network data: textContent only, selectable, scrollable. Copy uses the
  // async clipboard (a user gesture), else the old selection + copy command; when both
  // fail the text stays selected and the hint says how to copy it by hand.
  function messageBox(m) {
    const wrap = el('div', 'message');
    const text = el('div', 'msg-text', m.text);
    text.setAttribute('role', 'document');
    text.setAttribute('aria-label', m.label);
    text.tabIndex = 0;
    text.dataset.key = 'msg:text';
    const hint = el('p', 'msg-hint');
    hint.setAttribute('role', 'status');
    const copy = el('button', 'btn copy', m.copied ? m.copied_label : m.copy_label);
    copy.type = 'button';
    copy.dataset.key = 'msg:copy';
    const select = () => {
      const range = document.createRange();
      range.selectNodeContents(text);
      const sel = window.getSelection();
      sel.removeAllRanges();
      sel.addRange(range);
    };
    copy.addEventListener('click', () => {
      const fallback = () => {
        select();
        let ok = false;
        try { ok = document.execCommand('copy'); } catch (e) { ok = false; }
        if (ok) send({ t: 'copy' }); else hint.textContent = m.copy_hint;
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(m.text).then(() => send({ t: 'copy' }), fallback);
      } else {
        fallback();
      }
    });
    wrap.append(text, copy, hint);
    return wrap;
  }

  function rows(v) {
    const list = el('ul', 'rows');
    if (v.rows_label) list.setAttribute('aria-label', v.rows_label);
    v.rows.forEach((r, i) => {
      const li = el('li', 'row');
      const info = el('span', 'info');
      info.append(el('span', 'name', r.name), el('span', 'platform', r.detail));
      li.append(info);
      if (r.badge) {
        const badge = el('span', 'badge badge-' + r.badge);
        badge.append(el('span', 'badge-icon', BADGE_ICON[r.badge] || ''), el('span', 'badge-text', r.badge_label));
        li.append(badge);
      }
      if (r.done) {
        li.classList.add('done');
        li.append(el('span', 'row-done', r.done_label));
      } else {
        const b = el('button', 'btn small', r.button);
        b.type = 'button';
        b.dataset.key = 'row:' + i;
        b.setAttribute('aria-label', r.aria);
        b.addEventListener('click', () => { b.disabled = true; send({ t: 'row', i }); });
        li.append(b);
      }
      list.append(li);
    });
    return list;
  }

  function codePanel(c) {
    const box = el('div', 'code code-' + c.state);
    box.setAttribute('role', 'group');
    box.setAttribute('aria-label', c.label);
    if (c.intro) box.append(el('p', 'code-intro', c.intro));
    const row = el('div', 'emoji-row');
    c.emoji.forEach((x) => {
      const cell = el('div', 'emoji-cell');
      const pic = el('span', 'emoji', x.emoji);
      pic.setAttribute('role', 'img');
      pic.setAttribute('aria-label', x.name);
      const name = el('span', 'emoji-name', x.name);
      name.setAttribute('aria-hidden', 'true');
      cell.append(pic, name);
      row.append(cell);
    });
    box.append(row);
    if (c.state === 'open' || c.state === 'saving') {
      const actions = el('div', 'code-actions');
      const later = el('button', 'btn', c.later_label);
      later.type = 'button';
      later.dataset.key = 'code:later';
      later.addEventListener('click', () => send({ t: 'later' }));
      const match = el('button', 'btn primary', c.match_label);
      match.type = 'button';
      match.dataset.key = 'code:match';
      match.addEventListener('click', () => send({ t: 'match' }));
      if (c.state === 'saving') { later.disabled = true; match.disabled = true; }
      actions.append(later, match);
      box.append(actions);
    } else if (c.result) {
      box.append(el('p', 'code-result', c.result));
    }
    return box;
  }

  // The legal screen: links to the embedded pages (they open in this window, with a link
  // back), then the checkboxes; Rust keeps their state (it survives that round trip) and
  // enables "Accept and continue" when all are ticked.
  function legalBlock(l) {
    const wrap = el('div', 'legal');
    const links = el('nav', 'legal-links');
    links.setAttribute('aria-label', l.links_label);
    l.links.forEach((x, i) => {
      if (i) links.append(document.createTextNode(' · '));
      const a = el('a', null, x.label);
      // Only our own relative pages (web.rs serves them; anything else is 404).
      if (/^legal\/[a-z]+\.(it|en)\.html$/.test(x.href)) a.href = x.href;
      a.dataset.key = 'link:' + i;
      links.append(a);
    });
    const checks = el('fieldset', 'checks');
    const legend = el('legend', 'sr-only', l.links_label);
    checks.append(legend);
    l.checks.forEach((c) => {
      const label = el('label', 'check');
      const box = el('input');
      box.type = 'checkbox';
      box.checked = !!c.on;
      box.dataset.key = 'chk:' + c.key;
      box.addEventListener('change', () => send({ t: 'tick', k: c.key, on: box.checked }));
      label.append(box, el('span', null, c.label));
      checks.append(label);
    });
    wrap.append(links, checks);
    return wrap;
  }

  // "Don't ask again until Hoppy closes": one real checkbox with its label (unticked by
  // default; Rust keeps its state and turns the accepting button's answer into "always").
  function rememberBox(r) {
    const wrap = el('div', 'remember');
    const label = el('label', 'check');
    const box = el('input');
    box.type = 'checkbox';
    box.checked = !!r.on;
    box.dataset.key = 'chk:remember';
    box.addEventListener('change', () => send({ t: 'remember', on: box.checked }));
    const text = el('span', 'option-text');
    text.append(el('span', 'check-label', r.label));
    if (r.hint) text.append(el('span', 'option-hint', r.hint));
    label.append(box, text);
    wrap.append(label);
    return wrap;
  }

  // "Send text" (Screen::Compose): a labelled file name field and text area. What is typed
  // lives in `draft`, so a re-render (Rust's answer to "Next") never loses it; "Next" sends
  // {t:'compose',name,text} (checked again in Rust: sendui::parse_text, textfile.rs). Enter in
  // the text area is a new line; Ctrl/Cmd+Enter (or Enter in the name field) = Next.
  const draft = { name: '', text: '' };
  let compose = null; // { view, area, count, error, local } while the page is shown
  const encoder = new TextEncoder();
  const humanSize = (n) => (n < 1024 ? n + ' B' : n < 1048576 ? (n / 1024).toFixed(1) + ' KB' : (n / 1048576).toFixed(1) + ' MB');
  const fillIn = (t, args) => t.replace(/\{([a-z]+)\}/g, (m, k) => (k in args ? String(args[k]) : m));
  const charCount = (t) => { let n = 0; for (const _ of t) n++; return n; };

  function composeCheck() {
    if (!compose) return 0;
    const c = compose.view;
    const bytes = encoder.encode(draft.text).length;
    compose.count.textContent = fillIn(c.counter, { chars: charCount(draft.text), size: humanSize(bytes) });
    const over = bytes > c.max_bytes;
    compose.count.classList.toggle('over', over);
    const msg = over ? fillIn(c.too_big, { size: humanSize(bytes) }) : compose.local || c.error;
    if (compose.error.textContent !== msg) compose.error.textContent = msg;
    const next = document.querySelector('[data-key="btn:next"]');
    if (next) next.disabled = over;
    return bytes;
  }

  function composeSubmit() {
    if (!compose) return;
    const c = compose.view;
    const bytes = composeCheck();
    if (!draft.text) {
      compose.local = c.empty;
      composeCheck();
      compose.area.focus();
      return;
    }
    if (bytes > c.max_bytes) return;
    const next = document.querySelector('[data-key="btn:next"]');
    if (next) next.disabled = true;
    send({ t: 'compose', name: draft.name, text: draft.text });
  }

  function composeBlock(c) {
    const wrap = el('div', 'compose');
    // The problem (empty, too long, a bad name) above the fields: always in view.
    const error = el('p', 'compose-error');
    error.id = 'compose-error';
    error.setAttribute('role', 'alert');
    wrap.append(error);
    const field = (id, label, input) => {
      const l = el('label', 'field-label', label);
      l.htmlFor = id;
      input.id = id;
      wrap.append(l, input);
    };
    const name = el('input', 'field');
    name.type = 'text';
    name.value = draft.name;
    name.placeholder = c.name_placeholder;
    name.maxLength = 255;
    name.autocomplete = 'off';
    name.spellcheck = false;
    name.dataset.key = 'compose:name';
    name.addEventListener('input', () => { draft.name = name.value; c.error = ''; compose.local = ''; composeCheck(); });
    name.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.isComposing) { e.preventDefault(); composeSubmit(); }
    });
    const area = el('textarea', 'field area');
    area.value = draft.text;
    area.rows = 7;
    area.dataset.key = 'compose:text';
    area.setAttribute('aria-describedby', 'compose-count compose-keys compose-error');
    area.addEventListener('input', () => { draft.text = area.value; compose.local = ''; composeCheck(); });
    area.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && (e.ctrlKey || e.metaKey) && !e.isComposing) { e.preventDefault(); composeSubmit(); }
    });
    field('compose-name', c.name_label, name);
    field('compose-text', c.text_label, area);
    const count = el('p', 'counter');
    count.id = 'compose-count';
    const keys = el('p', 'keys', c.keys);
    keys.id = 'compose-keys';
    wrap.append(count, keys);
    compose = { view: c, area, count, error, local: '' };
    return wrap;
  }

  function render(v) {
    if (!v || typeof v !== 'object') return;
    const focusedKey = keyOf(document.activeElement);
    const screenChanged = v.screen !== lastScreen;
    view = v;
    root.dataset.screen = v.screen;
    root.dataset.tone = v.tone;
    root.dataset.busy = v.busy ? '1' : '0';

    const mascot = $('mascot');
    if (mascot.dataset.kind !== v.mascot) mascot.dataset.kind = v.mascot;
    hoppy.setMood();
    $('decor').textContent = v.decor || '';
    $('header').textContent = v.header;
    $('title').textContent = v.title;

    const body = $('body');
    const parts = [];
    if (v.facts && v.facts.length) parts.push(facts(v));
    if (v.text) parts.push(el('p', 'text', v.text));
    compose = null;
    if (v.compose) parts.push(composeBlock(v.compose));
    if (v.tips.length) {
      const tips = el('ol', 'tips');
      v.tips.forEach((t) => tips.append(el('li', null, t)));
      parts.push(tips);
    }
    if (v.devices.length) parts.push(deviceList(v));
    if (v.progress) parts.push(progress(v));
    if (v.note) parts.push(el('p', 'note', v.note));
    if (v.code) parts.push(codePanel(v.code));
    // Dialogs: the offered files after the security line and the code.
    if (v.items && v.items.length) parts.push(itemList(v));
    if (v.legal) parts.push(legalBlock(v.legal));
    if (v.groups && v.groups.length) parts.push(groups(v));
    if (v.picks) parts.push(picks(v.picks));
    if (v.message) parts.push(messageBox(v.message));
    if (v.rows && v.rows.length) parts.push(rows(v));
    if (v.remember) parts.push(rememberBox(v.remember));
    if (v.footnote) parts.push(el('p', 'footnote', v.footnote));
    body.replaceChildren(...parts);

    const footer = $('footer');
    const buttons = v.buttons.map((b) => {
      const x = el('button', b.primary ? 'btn primary' : 'btn', b.label);
      x.type = 'button';
      x.disabled = !!b.disabled;
      const msg = { t: b.action };
      if (typeof b.i === 'number') msg.i = b.i;
      x.dataset.key = 'btn:' + b.action + (typeof b.i === 'number' ? ':' + b.i : '');
      // "Next" of "Send text" carries what was typed.
      x.addEventListener('click', () => (b.action === 'next' ? composeSubmit() : send(msg)));
      return x;
    });
    footer.replaceChildren(...buttons);
    composeCheck();
    // Long text (key changed, firewall hint) scrolls: then keyboard users can focus and
    // scroll it too (WCAG 2.1.1). Measured once the footer has its final height.
    if (body.scrollHeight > body.clientHeight + 1) {
      body.tabIndex = 0;
    } else {
      body.removeAttribute('tabindex');
    }

    // Screen readers: announce the new title (and the panel's result) once per change.
    if (screenChanged || (v.code && v.code.result)) {
      const live = [v.title, v.text, v.code && v.code.result].filter(Boolean).join('. ');
      if ($('live').textContent !== live) $('live').textContent = live;
    }

    let target = null;
    if (!screenChanged && focusedKey) target = document.querySelector('[data-key="' + focusedKey + '"]');
    // Dialogs name their first focus (the accept question: Decline, never Accept).
    if (!target && screenChanged && /^[a-z]+(:[a-z0-9]+)*$/.test(v.focus || '')) {
      target = document.querySelector('[data-key="' + v.focus + '"]');
    }
    // Legal screen: the first empty checkbox, then "Accept and continue" once enabled.
    if (!target && (screenChanged || !document.activeElement || document.activeElement === document.body)) {
      target = document.querySelector('button.device') ||
        document.querySelector('.code button.primary') ||
        document.querySelector('.check input:not(:checked)') ||
        document.querySelector('.footer .btn.primary:not(:disabled)') ||
        document.querySelector('.footer .btn:not(:disabled)');
    }
    if (target && !target.disabled) target.focus({ preventScroll: true });
    if (screenChanged) {
      const panel = $('panel');
      panel.classList.remove('enter');
      void panel.offsetWidth; // restart the entry animation
      panel.classList.add('enter');
    }
    lastScreen = v.screen;
  }

  function init(cfg) {
    if (!cfg || typeof cfg !== 'object') return;
    if (/^[a-z]+$/.test(cfg.theme || '')) root.dataset.theme = cfg.theme;
    if (cfg.lang === 'it' || cfg.lang === 'en') root.lang = cfg.lang;
    if (cfg.title) document.title = cfg.title;
  }

  window.hoppy = Object.freeze({ init, render });

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      // A typed text is not thrown away by a stray Esc: Cancel is one Tab away.
      if (compose && draft.text) return;
      send({ t: 'escape' });
    }
  });
  // No browser behaviour: context menu, file drops (would navigate), text drags.
  document.addEventListener('contextmenu', (e) => e.preventDefault());
  ['dragover', 'drop', 'dragstart'].forEach((t) => document.addEventListener(t, (e) => e.preventDefault()));
  // Animations rest while the window is hidden or minimised.
  // Hoppy alive (app-forge kit, js/mascot-live.js, the cheap parts): the eyes follow the pointer and glance
  // around by themselves, a click makes him hop and blush with love, two idle minutes put him to sleep.
  // Nothing moves with reduced motion. Moods: the view's `mascot` (sendui::Mascot) → data-mood.
  const hoppy = (() => {
    const MOOD = { idle: 'happy', look: 'sad', happy: 'joy', sending: 'joy', wow: 'wow', oops: 'oops', think: 'think' };
    const box = $('mascot');
    const art = box.querySelector('.m');
    const svg = box.querySelector('svg');
    const still = () => window.matchMedia('(prefers-reduced-motion: reduce)').matches;
    const look = { x: 0, y: 0, tx: 0, ty: 0, raf: 0, moved: 0 };
    let petted = 0;
    let asleep = false;
    let sleepTimer = 0;
    const setMood = () => {
      if (!svg) return;
      const kind = box.dataset.kind || 'idle';
      let mood = MOOD[kind] || 'happy';
      if (Date.now() < petted) mood = 'love';
      else if (asleep && kind === 'idle') mood = 'sleep';
      if (svg.dataset.mood !== mood) svg.dataset.mood = mood;
    };
    const apply = () => {
      const l = svg.querySelector('.m-look');
      if (l) l.setAttribute('transform', `translate(${look.x.toFixed(2)} ${look.y.toFixed(2)})`);
      svg.querySelectorAll('.m-shine').forEach((s) => {
        s.setAttribute('transform', `translate(${(-look.x * 0.35).toFixed(2)} ${(-look.y * 0.35).toFixed(2)})`);
      });
    };
    const loop = () => {
      look.x += (look.tx - look.x) * 0.16;
      look.y += (look.ty - look.y) * 0.16;
      apply();
      look.raf = Math.abs(look.tx - look.x) + Math.abs(look.ty - look.y) > 0.02 ? requestAnimationFrame(loop) : 0;
    };
    const lookAt = (dx, dy) => {
      if (still() || !svg) return;
      const d = Math.hypot(dx, dy) || 1;
      const k = Math.min(2.6, d / 60);
      look.tx = (dx / d) * k;
      look.ty = (dy / d) * k * 0.8;
      if (!look.raf) look.raf = requestAnimationFrame(loop);
    };
    const wake = () => {
      clearTimeout(sleepTimer);
      if (asleep) { asleep = false; setMood(); }
      sleepTimer = setTimeout(() => { asleep = true; setMood(); }, 120000);
    };
    if (svg) {
      addEventListener('pointermove', (e) => {
        look.moved = performance.now();
        const r = box.getBoundingClientRect();
        lookAt(e.clientX - (r.left + r.width / 2), e.clientY - (r.top + r.height * 0.4));
        wake();
      }, { passive: true });
      addEventListener('keydown', wake);
      const glance = () => {
        const lost = box.dataset.kind === 'look';
        if (!document.hidden && svg.dataset.mood !== 'sleep' && performance.now() - look.moved > 4000) {
          const a = Math.random() * Math.PI * 2;
          const far = !lost && Math.random() < 0.35 ? 0 : 60 + Math.random() * 80;
          lookAt(Math.cos(a) * far, Math.sin(a) * far * 0.6);
        }
        setTimeout(glance, (lost ? 1400 : 2200) + Math.random() * 3200);
      };
      setTimeout(glance, 1500);
      box.addEventListener('click', () => {
        wake();
        petted = Date.now() + 1600;
        setMood();
        setTimeout(setMood, 1650);
        if (still()) return;
        art.classList.remove('jump');
        void art.offsetWidth; // restart the hop
        art.classList.add('jump');
      });
      art.addEventListener('animationend', (e) => { if (e.animationName === 'm-jump') art.classList.remove('jump'); });
      wake();
    }
    return { setMood };
  })();

  const rest = () => { root.classList.toggle('paused', document.hidden); };
  document.addEventListener('visibilitychange', rest);
  rest();

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', () => send({ t: 'ready' }));
  } else {
    send({ t: 'ready' });
  }
})();
