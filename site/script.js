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
  fill.style.width = `${percent}%`;
  bar.replaceChildren(fill);
  const label = document.querySelector(`[data-phase-percent="${phase}"]`);
  if (label) label.textContent = `${passed} OF ${all.length} · ${percent}%`;
});

const slides = [...document.querySelectorAll('.hero-slide')];
const dots = [...document.querySelectorAll('[data-carousel-to]')];
const slideCount = document.querySelector('[data-slide-count]');
const pauseButton = document.querySelector('[data-carousel-pause]');
const carousel = document.querySelector('.hero-copy');
const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)').matches;

if (slides.length > 1 && carousel) {
  let currentSlide = 0;
  let timer = null;
  let paused = reducedMotion;

  const showSlide = index => {
    currentSlide = (index + slides.length) % slides.length;
    slides.forEach((slide, i) => {
      const active = i === currentSlide;
      slide.classList.toggle('is-active', active);
      slide.setAttribute('aria-hidden', String(!active));
      slide.inert = !active;
    });
    dots.forEach((dot, i) => {
      const active = i === currentSlide;
      dot.classList.toggle('is-active', active);
      dot.setAttribute('aria-current', String(active));
    });
    if (slideCount) slideCount.textContent = String(currentSlide + 1).padStart(2, '0');
  };

  const stopTimer = () => {
    window.clearInterval(timer);
    timer = null;
  };
  const startTimer = () => {
    stopTimer();
    if (!paused && !document.hidden) timer = window.setInterval(() => showSlide(currentSlide + 1), 6500);
  };

  document.querySelector('[data-carousel-prev]')?.addEventListener('click', () => { showSlide(currentSlide - 1); startTimer(); });
  document.querySelector('[data-carousel-next]')?.addEventListener('click', () => { showSlide(currentSlide + 1); startTimer(); });
  dots.forEach(dot => dot.addEventListener('click', () => { showSlide(Number(dot.dataset.carouselTo)); startTimer(); }));
  pauseButton?.addEventListener('click', () => {
    paused = !paused;
    pauseButton.setAttribute('aria-pressed', String(paused));
    pauseButton.textContent = paused ? 'Play' : 'Pause';
    if (paused) stopTimer(); else startTimer();
  });
  carousel.addEventListener('pointerenter', stopTimer);
  carousel.addEventListener('pointerleave', startTimer);
  carousel.addEventListener('focusin', stopTimer);
  carousel.addEventListener('focusout', event => { if (!carousel.contains(event.relatedTarget)) startTimer(); });
  document.addEventListener('visibilitychange', startTimer);
  showSlide(0);
  startTimer();
}

// Marks the menu entry of the section being read, as the app does for its pages.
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
