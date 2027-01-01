// 导出网页里的时序图逐步播放。规则都在 Rust 里算好（media/mermaid_engine/playback.rs），这里只管显示。
// <figure data-play> 是 JSON：
//   title?  actors: [名字]
//   steps:  [{ text, from: [参与者], to?, bad?, hint?, data?: [名称, 旧值, 新值], in?: [[分支框, 第几支]] }]
//   cases:  [{ name, route: [步骤] }]，情况不多时有
//   forks:  [{ options: [{ name, branch }], in, start, stop }]，情况太多时代替 cases，逐个分支框选
(function () {
  const box = document.getElementById('plume-play');
  if (!box || !box.showModal) return;
  const $ = (name) => box.querySelector('.plume-play-' + name);
  const [titleEl, casesEl, stage, heads, who, what, dataEl, bar, count, prevBtn, playBtn, nextBtn, speedBtn] =
    ['title', 'cases', 'stage', 'heads', 'who', 'what', 'data', 'bar', 'count', 'prev', 'toggle', 'next', 'speed'].map($);
  const words = box.dataset;
  const fill = (text, values) => text.replace(/\{(\w+)\}/g, (m, key) => (key in values ? values[key] : m));
  const calm = window.matchMedia('(prefers-reduced-motion: reduce)');
  const speeds = [[words.slow, 1.7], [words.normal, 1], [words.fast, 0.55]];
  const solo = 'solo' in words;

  let data = null;
  let svg = null;
  let groups = [];
  let actors = [];
  let dot = null;
  let choice = [];
  let route = [];
  let at = 0;
  let timer = 0;
  let playing = false;
  let speed = 1;
  let prevOverflow = '';

  const el = (tag, cls, text) => {
    const node = document.createElement(tag);
    if (cls) node.className = cls;
    if (text != null) node.textContent = text;
    return node;
  };

  /* ---- 选情况 ---- */
  const passes = (within) => within.every(([fork, branch]) => choice[fork] === branch);
  /** 逐个分支框选时：现在走得到哪些框，在哪一步被 break 截断 */
  const reach = () => {
    let stop = data.steps.length;
    const open = [];
    data.forks.forEach((fork, i) => {
      if (fork.start >= stop || !passes(fork.in)) return;
      open.push(i);
      if (fork.stop != null && choice[i] != null) stop = fork.stop;
    });
    return { open, stop };
  };
  const pickRoute = () => {
    if (data.cases) return data.cases[choice[0]].route;
    const { stop } = reach();
    return data.steps.map((_, i) => i).filter((i) => i < stop && passes(data.steps[i].in));
  };
  const drawCases = () => {
    casesEl.replaceChildren();
    if (data.cases) {
      casesEl.hidden = data.cases.length < 2;
      casesEl.classList.remove('many');
      data.cases.forEach((c, i) => {
        const btn = el('button', '', c.name);
        btn.type = 'button';
        btn.setAttribute('aria-pressed', String(i === choice[0]));
        btn.addEventListener('click', () => choose(0, i));
        casesEl.append(btn);
      });
      return;
    }
    casesEl.hidden = false;
    casesEl.classList.add('many');
    for (const i of reach().open) {
      const select = el('select');
      select.setAttribute('aria-label', words.cases);
      data.forks[i].options.forEach((o, n) => {
        const option = el('option', '', o.name);
        option.value = n;
        option.selected = o.branch === choice[i];
        select.append(option);
      });
      select.addEventListener('change', () => choose(i, data.forks[i].options[select.value].branch));
      casesEl.append(select);
    }
  };
  /** 换一种情况：停在和刚才不一样的第一步，前面相同的不用重放 */
  const choose = (i, value) => {
    stop();
    const before = route;
    choice[i] = value;
    apply();
    const same = route.findIndex((s, n) => s !== before[n]);
    show(Math.min(at, same < 0 ? route.length - 1 : same));
  };
  const apply = () => {
    route = pickRoute();
    const on = new Set(route);
    groups.forEach((g, i) => g.classList.toggle('off', !on.has(i)));
    const focused = casesEl.contains(document.activeElement) ? [...casesEl.children].indexOf(document.activeElement) : -1;
    drawCases();
    if (focused >= 0 && casesEl.children[focused]) casesEl.children[focused].focus({ preventScroll: true });
    bar.classList.toggle('many', route.length > 40);
    bar.replaceChildren(...route.map((s, n) => {
      const btn = el('button', data.steps[s].bad ? 'bad' : '');
      btn.type = 'button';
      btn.tabIndex = -1;
      btn.setAttribute('aria-label', fill(words.goTo, { n: n + 1 }));
      btn.addEventListener('click', () => { stop(); show(n); });
      btn.append(el('i'));
      return btn;
    }));
  };

  /* ---- 图 ---- */
  /** 箭头跟着当前步骤变色：每种标记多备强调色、失败色各一份 */
  const prepareMarkers = () => {
    svg.querySelectorAll('marker').forEach((m) => {
      const base = 'plume-play-' + m.id;
      for (const tail of ['', '-now', '-bad']) {
        const copy = m.cloneNode(true);
        copy.id = base + tail;
        if (tail) copy.classList.add('tint' + tail);
        m.before(copy);
      }
      m.remove();
    });
    svg.querySelectorAll('[marker-start],[marker-end]').forEach((line) => {
      for (const name of ['marker-start', 'marker-end']) {
        const id = /#([^)'"]+)/.exec(line.getAttribute(name) || '');
        if (id) line.setAttribute(name, 'url(#plume-play-' + id[1] + ')');
      }
    });
  };
  const tint = (g, tail) => {
    g.querySelectorAll('[marker-start],[marker-end]').forEach((line) => {
      for (const name of ['marker-start', 'marker-end']) {
        const url = line.getAttribute(name);
        if (url) line.setAttribute(name, url.replace(/(-now|-bad)?\)$/, tail + ')'));
      }
    });
  };
  const resize = () => {
    if (!svg) return;
    const { width, height } = svg.viewBox.baseVal;
    const k = Math.min(1.6, Math.max(0.85, (stage.clientWidth / width) * 0.85));
    svg.setAttribute('width', width * k);
    svg.setAttribute('height', height * k);
    /* 图比窗口窄时居中，名字栏铺满整行 */
    const row = Math.max(width * k, stage.clientWidth);
    heads.style.width = row + 'px';
    const mid = actors.map((g) => { const b = g.getBBox(); return (row - width * k) / 2 + (b.x + b.width / 2) * k; });
    [...heads.children].forEach((name, i) => {
      const gap = Math.min(...mid.filter((_, n) => n !== i).map((x) => Math.abs(x - mid[i])), width * k);
      name.style.left = mid[i] + 'px';
      name.style.maxWidth = gap - 8 + 'px';
    });
    heads.dataset.from = Math.min(...actors.map((g) => g.getBBox().y)) * k + 30;
    pinHeads();
    center(false);
  };
  const pinHeads = () => heads.classList.toggle('show', stage.scrollTop > heads.dataset.from);
  const center = (smooth) => {
    const g = groups[route[at]];
    if (!g) return;
    const r = g.getBoundingClientRect();
    const s = stage.getBoundingClientRect();
    stage.scrollTo({
      top: stage.scrollTop + r.top - s.top - (s.height - r.height) / 2,
      left: stage.scrollLeft + r.left - s.left - (s.width - r.width) / 2,
      behavior: smooth && !calm.matches ? 'smooth' : 'instant',
    });
  };

  /* ---- 播放 ---- */
  const show = (n, move = true) => {
    at = Math.max(0, Math.min(n, route.length - 1));
    const step = data.steps[route[at]];
    groups.forEach((g) => { g.classList.remove('now', 'done', 'bad'); tint(g, ''); });
    route.forEach((s, i) => { if (i < at) groups[s].classList.add('done'); });
    const now = groups[route[at]];
    now.classList.add('now');
    now.classList.toggle('bad', !!step.bad);
    tint(now, step.bad ? '-bad' : '-now');

    const ends = step.to == null ? step.from : [...step.from, step.to];
    actors.forEach((g, i) => {
      g.classList.toggle('on', ends.includes(i));
      heads.children[i].classList.toggle('on', ends.includes(i));
    });
    const names = step.from.map((i) => data.actors[i]).join('、');
    const self = step.to != null && step.from[0] === step.to;
    who.textContent = step.to == null || self ? names : names + ' → ' + data.actors[step.to];
    if (step.hint) who.append(el('span', 'plume-play-hint', step.hint));
    what.textContent = step.text;
    what.classList.toggle('bad', !!step.bad);

    /* 数据：还没变过的显示旧值，变过的显示最新值 */
    const values = new Map();
    route.forEach((s, i) => {
      const change = data.steps[s].data;
      if (!change) return;
      const [name, before, after] = change;
      if (!values.has(name)) values.set(name, { value: before, hit: false });
      if (i <= at) values.set(name, { value: after, hit: i === at });
    });
    dataEl.replaceChildren(...[...values].map(([name, v]) => {
      const chip = el('span', v.hit ? 'hit' : '', name);
      chip.append(el('b', '', v.value));
      return chip;
    }));

    [...bar.children].forEach((b, i) => { b.classList.toggle('done', i < at); b.classList.toggle('now', i === at); });
    count.textContent = fill(words.count, { n: at + 1, total: route.length });
    prevBtn.disabled = at === 0;
    nextBtn.disabled = at === route.length - 1;
    label();
    center(move);

    /* 小圆点沿箭头走一遍 */
    dot.getAnimations().forEach((a) => a.cancel());
    const line = now.querySelector('line');
    if (!move || !line || step.to == null || self || calm.matches) return;
    const point = (i) => 'translate(' + line.getAttribute('x' + i) + 'px,' + line.getAttribute('y' + i) + 'px)';
    dot.classList.toggle('bad', !!step.bad);
    dot.animate(
      [{ transform: point(1), opacity: 1 }, { transform: point(2), opacity: 1, offset: 0.92 }, { transform: point(2), opacity: 0 }],
      { duration: 900 * speeds[speed][1], easing: 'ease-in-out' },
    );
  };
  const label = () => {
    playBtn.textContent = playing ? words.pause : at === route.length - 1 ? words.replay : words.play;
    speedBtn.textContent = fill(words.speed, { name: speeds[speed][0] });
  };
  const stop = () => { playing = false; clearTimeout(timer); label(); };
  const tick = () => {
    clearTimeout(timer);
    /* 字多的步骤多停一会儿 */
    timer = setTimeout(() => {
      if (at >= route.length - 1) return stop();
      show(at + 1);
      tick();
    }, (1500 + 60 * data.steps[route[at]].text.length) * speeds[speed][1]);
  };
  const toggle = () => {
    if (playing) return stop();
    playing = true;
    show(at === route.length - 1 ? 0 : at);
    tick();
  };
  const go = (n) => { stop(); show(n); };

  /* ---- 打开和关闭 ---- */
  const headingBefore = (fig) => {
    let found = '';
    document.querySelectorAll('main :is(h1,h2,h3,h4,h5,h6)').forEach((h) => {
      if (h.compareDocumentPosition(fig) & Node.DOCUMENT_POSITION_FOLLOWING) found = h.textContent.trim();
    });
    return found;
  };
  const open = (fig, play) => {
    data = play;
    choice = data.cases ? [0] : data.forks.map((f) => f.options[0].branch);
    titleEl.textContent = data.title || (!solo && headingBefore(fig)) || document.title;
    svg = fig.querySelector('svg').cloneNode(true);
    svg.setAttribute('aria-hidden', 'true');
    prepareMarkers();
    groups = [...svg.querySelectorAll('[id*="plume-step-"]')];
    actors = [...svg.querySelectorAll('[id*="plume-actor-"]')];
    groups.forEach((g) => g.classList.add('plume-step'));
    dot = document.createElementNS('http://www.w3.org/2000/svg', 'circle');
    dot.setAttribute('class', 'plume-play-dot');
    dot.setAttribute('r', '6');
    svg.append(dot);
    heads.replaceChildren(...data.actors.map((name) => { const s = el('span', '', name); s.title = name; return s; }));
    stage.querySelectorAll('svg').forEach((old) => old.remove());
    stage.append(svg);
    prevOverflow = document.body.style.overflow;
    document.body.style.overflow = 'hidden';
    if (solo) box.show(); else box.showModal();
    apply();
    resize();
    show(0, false);
    playBtn.focus({ preventScroll: true });
  };
  box.addEventListener('close', () => {
    clearTimeout(timer);
    playing = false;
    document.body.style.overflow = prevOverflow;
    if (svg) svg.remove();
    svg = null;
    groups = [];
  });

  playBtn.addEventListener('click', toggle);
  prevBtn.addEventListener('click', () => go(at - 1));
  nextBtn.addEventListener('click', () => go(at + 1));
  speedBtn.addEventListener('click', () => {
    speed = (speed + 1) % speeds.length;
    label();
    if (playing) tick();
  });
  const closeBtn = $('close');
  if (closeBtn) closeBtn.addEventListener('click', () => box.close());
  /* 鼠标点过按钮后焦点还给窗口，接着按空格是播放，不是再按一次那个按钮 */
  box.addEventListener('click', (e) => {
    if (e.detail > 0 && e.target.closest('button') && box.open) box.focus({ preventScroll: true });
  });
  stage.addEventListener('scroll', pinHeads, { passive: true });
  new ResizeObserver(resize).observe(stage);
  window.addEventListener('keydown', (e) => {
    if (!box.open || e.ctrlKey || e.metaKey || e.altKey || e.target.tagName === 'SELECT') return;
    const act = { ArrowRight: () => go(at + 1), ArrowLeft: () => go(at - 1), Home: () => go(0), End: () => go(route.length - 1) };
    /* 用 Tab 选中的按钮，空格还是按它 */
    if (e.target.tagName !== 'BUTTON') act[' '] = toggle;
    if (!act[e.key]) return;
    e.preventDefault();
    act[e.key]();
  });

  document.querySelectorAll('main figure.mermaid[data-play]').forEach((fig) => {
    let play = null;
    try { play = JSON.parse(fig.dataset.play); } catch (_) { return; }
    if (!fig.querySelector('svg') || !play || !play.steps) return;
    if (solo) { open(fig, play); return; }
    const btn = el('button', 'plume-play-btn', words.open);
    btn.type = 'button';
    btn.addEventListener('click', (e) => { e.stopPropagation(); open(fig, play); });
    fig.append(btn);
  });
})();
