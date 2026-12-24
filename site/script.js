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
