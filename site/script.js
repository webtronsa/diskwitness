const menuButton = document.querySelector('.menu-toggle');
const nav = document.querySelector('.main-nav');

if (menuButton && nav) {
  menuButton.addEventListener('click', () => {
    const isOpen = menuButton.getAttribute('aria-expanded') === 'true';
    menuButton.setAttribute('aria-expanded', String(!isOpen));
    nav.classList.toggle('open', !isOpen);
    menuButton.querySelector('span').textContent = isOpen ? '＋' : '−';
  });
  nav.addEventListener('click', event => {
    if (event.target.closest('a')) {
      menuButton.setAttribute('aria-expanded', 'false');
      nav.classList.remove('open');
      menuButton.querySelector('span').textContent = '＋';
    }
  });
}

document.querySelectorAll('[data-year]').forEach(node => {
  node.textContent = String(new Date().getFullYear());
});

// Phase percentages: features that passed their tests, out of all listed for that phase.
document.querySelectorAll('[data-phase-bar]').forEach(bar => {
  const phase = bar.dataset.phaseBar;
  const all = document.querySelectorAll(`li[data-phase="${phase}"]`);
  const passed = [...all].filter(item => item.matches('.done, .next')).length;
  const percent = all.length ? Math.floor(passed / all.length * 100) : 0;
  const fill = document.createElement('span');
  fill.dataset.width = `${percent}%`;
  fill.style.width = fill.dataset.width;
  bar.replaceChildren(fill);
  const label = document.querySelector(`[data-phase-percent="${phase}"]`);
  if (label) label.textContent = `${passed} OF ${all.length} · ${percent}%`;
});

// Marks the menu entry of the section being read.
const sections = [...document.querySelectorAll('.nav-item[href^="#"]')]
  .map(link => [link, document.querySelector(link.getAttribute('href'))]).filter(([, section]) => section)
  .sort((a, b) => a[1].offsetTop - b[1].offsetTop);
if (sections.length) {
  const mark = () => {
    const at = window.innerHeight * 0.35;
    const now = sections.filter(([, section]) => section.getBoundingClientRect().top <= at).pop();
    sections.forEach(entry => {
      entry[0].classList.toggle('active', entry === now);
      if (entry === now) entry[0].setAttribute('aria-current', 'true'); else entry[0].removeAttribute('aria-current');
    });
  };
  window.addEventListener('scroll', mark, { passive: true });
  mark();
}

// Look up a file type.
const typeForm = document.querySelector('.type-search');
if (typeForm) {
  const box = typeForm.querySelector('input'), answer = typeForm.querySelector('.type-answer');
  const grid = document.querySelector('.type-grid');
  const same = { jpeg: 'jpg', tiff: 'tif', heif: 'heic', mpeg4: 'mp4', m4b: 'm4a', m4v: 'mp4', midi: 'rmi', mid: 'rmi', '3g2': '3gp', db: 'sqlite', reg: 'registry' };
  const types = [...grid.querySelectorAll('li')];
  const look = () => {
    const typed = box.value.trim().toLowerCase().replace(/^.*\./, '');
    const word = same[typed] || typed;
    let hits = types.filter(type => type.dataset.type === word);
    if (!hits.length && word.length > 1) hits = types.filter(type => type.dataset.type.startsWith(word) || type.textContent.toLowerCase().includes(word) || type.closest('article').querySelector('h3').textContent.toLowerCase().includes(word));
    types.forEach(type => type.classList.toggle('is-match', hits.includes(type)));
    grid.classList.toggle('is-searching', hits.length > 0);
    answer.classList.toggle('is-yes', hits.length > 0);
    answer.textContent = word.length < 2 ? '' : hits.length === 1 ? `Yes, the deep scan finds .${hits[0].dataset.type} files.`
      : hits.length ? `Yes, ${hits.length} matching types: ${hits.slice(0, 6).map(type => `.${type.dataset.type}`).join(', ')}${hits.length > 6 ? ' and more' : ''}.`
        : 'The deep scan does not know that one yet. A deleted file may still come back by name.';
  };
  box.addEventListener('input', look);
  typeForm.addEventListener('submit', event => event.preventDefault());
}

const still = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
const finePointer = window.matchMedia('(hover: hover) and (pointer: fine)').matches;

// The 3D slider at the top of the home page.
const hero = document.querySelector('.hero');
if (hero) {
  const slides = [...hero.querySelectorAll('.hero-slide')];
  const scenes = [...hero.querySelectorAll('.scene')];
  const tabs = [...hero.querySelectorAll('.hero-tab')];
  const stage = hero.querySelector('.hero-stage');
  const pause = hero.querySelector('[data-pause]');
  const names = ['files', 'ransom', 'raid', 'ai'];
  const wait = 7000;
  let now = 0, playing = !still, held = false, seen = true, left = wait, started = 0, timer = 0;

  const stop = () => {
    if (timer) { clearTimeout(timer); timer = 0; left -= performance.now() - started; }
  };
  const run = () => {
    stop();
    const go = playing && !held && seen && !document.hidden;
    hero.classList.toggle('is-playing', playing);
    hero.classList.toggle('is-held', !go);
    if (go) { started = performance.now(); timer = setTimeout(() => { timer = 0; show(now + 1); }, Math.max(left, 300)); }
  };
  const show = to => {
    now = (to + slides.length) % slides.length;
    slides.forEach((slide, k) => { slide.classList.toggle('is-active', k === now); slide.inert = k !== now; });
    scenes.forEach((scene, k) => {
      const ahead = (k - now + slides.length) % slides.length;
      scene.dataset.pos = ahead === slides.length - 1 ? -1 : ahead;
    });
    tabs.forEach((tab, k) => { tab.classList.toggle('is-active', k === now); tab.setAttribute('aria-current', String(k === now)); });
    hero.dataset.scene = names[now];
    stop();
    left = wait;
    run();
  };

  hero.querySelector('[data-prev]').addEventListener('click', () => show(now - 1));
  hero.querySelector('[data-next]').addEventListener('click', () => show(now + 1));
  tabs.forEach((tab, k) => tab.addEventListener('click', () => show(k)));
  const label = () => { pause.textContent = playing ? 'Pause' : 'Play'; };
  pause.addEventListener('click', () => { playing = !playing; stop(); left = wait; label(); run(); });
  hero.addEventListener('keydown', event => {
    if (event.key === 'ArrowLeft') show(now - 1);
    if (event.key === 'ArrowRight') show(now + 1);
  });

  // Hold while someone reads, points or tabs through it.
  const hold = value => { if (held !== value) { held = value; run(); } };
  if (finePointer) {
    const copy = hero.querySelector('.hero-grid');
    copy.addEventListener('pointerenter', () => hold(true));
    copy.addEventListener('pointerleave', () => hold(hero.contains(document.activeElement)));
  }
  hero.addEventListener('focusin', event => { if (event.target.matches(':focus-visible')) hold(true); });
  hero.addEventListener('focusout', event => { if (!hero.contains(event.relatedTarget)) hold(false); });
  document.addEventListener('visibilitychange', run);
  new IntersectionObserver(([entry]) => { seen = entry.isIntersecting; run(); }, { threshold: 0.2 }).observe(hero);

  // Drag or swipe turns it; moving the mouse tilts the layers.
  let from = null;
  stage.addEventListener('pointerdown', event => { from = event.clientX; });
  window.addEventListener('pointerup', event => {
    if (from !== null && Math.abs(event.clientX - from) > 40) show(now + (event.clientX < from ? 1 : -1));
    from = null;
  });
  window.addEventListener('pointercancel', () => { from = null; });
  if (finePointer && !still) {
    hero.addEventListener('pointermove', event => {
      const box = hero.getBoundingClientRect();
      stage.style.setProperty('--ry', `${((event.clientX - box.left) / box.width - 0.5) * 26}deg`);
      stage.style.setProperty('--rx', `${(0.5 - (event.clientY - box.top) / box.height) * 18}deg`);
    });
    hero.addEventListener('pointerleave', () => { stage.style.setProperty('--ry', '0deg'); stage.style.setProperty('--rx', '0deg'); });
  }
  label();
  show(0);
}

if (!still && 'IntersectionObserver' in window) {
  // Things turn into view as you scroll. Only what is still below the screen is hidden first.
  const groups = '.stat-grid > div, .stop-inner, .section-heading, .situation, .how-steps li, .app-window, .device-grid article, .type-grid article, .spotlight, .download-card, .safe-grid article, .feature-group, .roadmap-step, .faq-list details, .kb-topic, .resources-index > a';
  const waiting = new Set();
  const bring = target => {
    if (!waiting.delete(target)) return;
    arrive.unobserve(target);
    target.classList.add('is-in');
    target.querySelectorAll('.step-progress span').forEach(bar => { bar.style.width = bar.dataset.width; });
    const number = target.querySelector('[data-count]');
    if (number) count(number);
    // Hand the element back, so its own hover movement works again.
    setTimeout(() => target.classList.remove('reveal', 'is-in', 'from-left', 'from-right'), 1700);
  };
  const arrive = new IntersectionObserver(entries => entries.forEach(entry => { if (entry.isIntersecting) bring(entry.target); }), { threshold: 0.08 });
  // A jump or a fast scroll can skip blocks: whatever is already above the screen appears too.
  const passed = () => waiting.forEach(node => { if (node.getBoundingClientRect().bottom < 0) bring(node); });
  let due = 0;
  window.addEventListener('scroll', () => { if (!due) due = setTimeout(() => { due = 0; passed(); }, 200); }, { passive: true });
  window.addEventListener('beforeprint', () => waiting.forEach(bring));
  const count = node => {
    const end = Number(node.dataset.count), begin = performance.now();
    const step = time => {
      const part = Math.min(Math.max((time - begin) / 1300, 0), 1);
      node.textContent = String(Math.round(end * (1 - (1 - part) ** 3)));
      if (part < 1) requestAnimationFrame(step);
    };
    requestAnimationFrame(step);
  };
  document.querySelectorAll(groups).forEach(node => {
    if (node.getBoundingClientRect().top < window.innerHeight * 0.9) return;
    const row = [...node.parentElement.children].indexOf(node);
    node.style.setProperty('--wait', `${node.matches('.feature-group, .kb-topic, .spotlight') ? 0 : (row % 4) * 0.09}s`);
    node.classList.add('reveal');
    if (node.matches('.how-steps li') || node.matches('.spotlight:nth-child(odd)')) node.classList.add('from-left');
    if (node.matches('.app-window') || node.matches('.spotlight:nth-child(even)')) node.classList.add('from-right');
    node.querySelectorAll('.step-progress span').forEach(bar => { bar.style.width = '0'; });
    waiting.add(node);
    arrive.observe(node);
  });

  // Endless movement rests while it is off the screen.
  const rest = new IntersectionObserver(entries => entries.forEach(entry => entry.target.classList.toggle('away', !entry.isIntersecting)));
  document.querySelectorAll('.stat-band, .spotlight, .closing-band, .inner-hero').forEach(node => rest.observe(node));

  // Cards lean towards the mouse.
  if (finePointer) document.querySelectorAll('.situation, .device-grid article, .type-grid article').forEach(card => {
    const shine = document.createElement('span');
    shine.className = 'shine';
    card.append(shine);
    card.addEventListener('pointermove', event => {
      if (card.classList.contains('reveal')) return;
      const box = card.getBoundingClientRect();
      const x = (event.clientX - box.left) / box.width, y = (event.clientY - box.top) / box.height;
      card.style.setProperty('--ry', `${(x - 0.5) * 16}deg`);
      card.style.setProperty('--rx', `${(0.5 - y) * 14}deg`);
      card.style.setProperty('--mx', `${x * 100}%`);
      card.style.setProperty('--my', `${y * 100}%`);
      card.classList.add('tilting');
    });
    card.addEventListener('pointerleave', () => card.classList.remove('tilting'));
  });
}
