(function (root) {
  'use strict';

  function searchField(trigger = false) {
    const elements = root.read({ full: true }).elements || [];
    const top = elements.filter((e) => e.on_screen !== false && e.frame && e.frame.y < 240);
    const fields = top.filter((e) =>
      e.role === 'search_field' || e.identifier === 'CenterSearchTextField' ||
      (e.role === 'text_field' && /검색|search/i.test([e.identifier, e.label, e.placeholder, e.hint].join(' '))),
    );
    if (trigger) return fields[0] || top.find((e) => /검색|search/i.test(e.label || ''));
    const field = fields.find((e) => e.focused) || fields[0];
    if (!field || field.focused === false || elements.some((e) => e.focused && e !== field)) {
      throw new Error('쿠팡 검색창을 확인할 수 없습니다');
    }
    return field;
  }

  function typeQuery(query, { submit = false, dismissPopups } = {}) {
    let trigger = searchField(true);
    if (!trigger && dismissPopups) {
      dismissPopups();
      trigger = searchField(true);
    }
    if (!trigger) throw new Error('쿠팡 검색창을 찾을 수 없습니다');
    const before = trigger.value ?? '';
    root.tap(centerOf(trigger), { timeout_ms: 0 });
    root.sleep(400);
    if ((searchField().value ?? '') !== before) throw new Error('쿠팡 검색창 내용이 바뀌었습니다');
    // An identical paste raises value_unchanged, so type would withhold submission.
    if (submit && before === query) return root.key('Return');
    return root.type(query, { clear: before !== '', submit });
  }

  root.coupang = { typeQuery, searchField };
})(globalThis);
