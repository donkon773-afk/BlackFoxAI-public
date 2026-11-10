
(function () {
  'use strict';
  const describe = ({ cloud = false, share = false, noHistory = false } = {}) => ({
    environment: true,
    memoryRead: !noHistory && (!cloud || share),
    captureFinal: !noHistory,
    otherUsers: false,
  });
  window.HUB_CONTEXT_GUIDE = { describe };
  if (!window.Atlas) return;
  Atlas.mod('workspace', () => {
    const A = Atlas, host = A.$('#wm-flow');
    if (!host) return;
    const target = A.$('#wm-target'), share = A.$('#wm-share'), noHistory = A.$('#wm-no-history');
    const render = () => {
      const state = describe({ cloud: target.value === 'cloud', share: share.checked, noHistory: noHistory.checked });
      const cards = [
        ['Описание среды', 'Добавляется: хаб, канал, узел, роль оператора и рабочая сессия.', 'srv'],
        ['Подбор памяти', state.memoryRead ? 'Свои записи и опубликованная память хаба — с ограничением объёма.' : 'Память не включается в этот запрос.', 'mem'],
        ['Завершённый ответ', state.captureFinal ? 'Может быть сохранён в личную кратковременную память хаба.' : 'Автоматическое сохранение для задачи отключено.', 'inf'],
      ];
      A.clear(host);
      cards.forEach(([title, text, color], i) => host.append(A.el('div', { class: 'card', style: 'border-top:4px solid var(--' + color + ')' },
        A.el('span', { class: 'tag', text: String(i + 1).padStart(2, '0') }),
        A.el('h4', { text: title }), A.el('p', { text }))));
      A.$('#wm-result').textContent = noHistory.checked
        ? '«Не читать чат» отключает чтение и автоматическое сохранение памяти. Описание среды остаётся.'
        : target.value === 'cloud' && !share.checked
          ? 'В облако уйдёт описание среды без памяти. Завершённый ответ всё ещё может сохраниться локально в хабе.'
          : 'Выбранная модель получает только вашу личную и опубликованную память. Другие личные записи недоступны.';
    };
    [target, share, noHistory].forEach(el => el.addEventListener('change', render));
    render();
  });
})();
