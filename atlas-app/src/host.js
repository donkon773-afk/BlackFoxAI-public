// Связь страницы с окном. Сам атлас о приложении не знает.
(() => {
  const send = m => window.ipc.postMessage(m);
  addEventListener('DOMContentLoaded', () => {
    const root = document.documentElement; // раньше этого события корня страницы ещё нет
    send('lang ' + root.lang);
    let last = '';
    const paint = () => {
      const s = getComputedStyle(root), m = 'ground ' + s.getPropertyValue('--ground').trim() + ' ' + s.getPropertyValue('--on').trim();
      if (m !== last) send(last = m);
    };
    new MutationObserver(paint).observe(root, {attributes: true, attributeFilter: ['style']});
    paint();
  });
  // При смене языка читатель остаётся в том же разделе.
  addEventListener('click', e => {
    const a = e.target.closest?.('.langs a');
    if (a) a.hash = document.querySelector('.bar nav a[aria-current]')?.hash ?? '';
  }, true);
  addEventListener('keydown', e => {
    if (e.key === 'F11') { e.preventDefault(); send('fullscreen'); }
    else if (e.key === 'Escape') send('escape');
  });
})();
