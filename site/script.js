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
    pauseButton.textContent = paused ? 'PLAY' : 'PAUSE';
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

const heroArt = document.querySelector('.hero-art');
if (heroArt && !reducedMotion && window.matchMedia('(pointer: fine)').matches) {
  heroArt.addEventListener('pointermove', event => {
    const box = heroArt.getBoundingClientRect();
    const x = (event.clientX - box.left) / box.width - 0.5;
    const y = (event.clientY - box.top) / box.height - 0.5;
    heroArt.style.setProperty('--tilt-y', `${(x * 7).toFixed(2)}deg`);
    heroArt.style.setProperty('--tilt-x', `${(-y * 6).toFixed(2)}deg`);
  });
  heroArt.addEventListener('pointerleave', () => {
    heroArt.style.setProperty('--tilt-x', '0deg');
    heroArt.style.setProperty('--tilt-y', '0deg');
  });
}

if (!reducedMotion && 'IntersectionObserver' in window) {
  const animated = document.querySelectorAll('.principle-card, .capability-list article, .format-board, .roadmap-step, .about-copy, .values-list article, .name-note, .license-main, .credit-card, .license-foot');
  animated.forEach(item => item.classList.add('reveal-item'));
  document.body.classList.add('motion-ready');
  const observer = new IntersectionObserver(entries => {
    entries.forEach(entry => {
      if (entry.isIntersecting) {
        entry.target.classList.add('is-revealed');
        observer.unobserve(entry.target);
      }
    });
  }, { threshold: 0.14, rootMargin: '0px 0px -30px 0px' });
  animated.forEach(item => observer.observe(item));
}
