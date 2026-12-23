// A page is an ordered list of visible rows. Only the previous page can overlap it.
(function (root) {
  'use strict';

  const POSITION_TOLERANCE = 4;
  const PIN_TOLERANCE = 2;

  function rowDrift(previous, row, shift) {
    if (previous.item.rawLabel !== row.item.rawLabel) return Infinity;
    return Math.abs(previous.y - row.y - shift);
  }

  function overlapLength(previous, rows, top, bottom, height) {
    let best = { count: 0, missing: Infinity, distance: Infinity };
    for (let count = Math.min(previous.length, rows.length); count > 0; count -= 1) {
      const start = previous.length - count;
      const shift = previous[start].y - rows[0].y;
      if (shift <= 0) continue;
      const aligned = previous.slice(start).every((prev, i) => rowDrift(prev, rows[i], shift) <= POSITION_TOLERANCE);
      if (!aligned) continue;

      // Project the two unmatched neighbors onto the opposite screens. A row that
      // would still be visible there is evidence against this alignment. Only break
      // ties with the nominal drag (geometry::scroll_step), which can stop short.
      const before = previous[start - 1];
      const after = rows[count];
      const missing = (before ? Math.max(0, before.y - shift - top) : 0)
        + (after ? Math.max(0, bottom - (after.y + shift)) : 0);
      const distance = Math.abs(shift - 0.36 * height);
      if (missing < best.missing || (missing === best.missing && distance < best.distance)) {
        best = { count, missing, distance };
      }
    }
    return best.count;
  }

  function newRows(previous, rows, top, bottom, height) {
    const overlap = overlapLength(previous, rows, top, bottom, height);
    if (overlap || !previous.length) return rows.slice(overlap);

    // A repeated row can land at exactly the same y. Only pair stationary
    // controls when the full pages could not be aligned by a single shift.
    const movingBefore = previous.slice();
    const moving = rows.filter((row) => {
      const pinned = movingBefore.findIndex((prev) => rowDrift(prev, row, 0) <= PIN_TOLERANCE);
      if (pinned < 0) return true;
      movingBefore.splice(pinned, 1);
      return false;
    });
    return moving.slice(overlapLength(movingBefore, moving, top, bottom, height));
  }

  // parseRow runs in screen order and returns null, an item with rawLabel, or a
  // {rawLabel, date, isHeader: true} heading that scrolls with the items.
  root.readScrollingList = function ({ maxScrolls, limit = Infinity, top = 0, bottomInset = 0, delayMs = 350, parseRow }) {
    const items = [];
    let currentDate = null;
    let previous = [];
    let scrolls = 0;
    for (;;) {
      const screen = root.read();
      const { height } = screenSize(screen);
      const bottom = height - bottomInset;
      const elements = (screen.elements || [])
        .filter((el) => el.on_screen !== false && el.frame && typeof el.label === 'string'
          && el.frame.y >= top && el.frame.y <= bottom)
        .sort((a, b) => a.frame.y - b.frame.y || a.frame.x - b.frame.x);
      const rows = [];
      for (const el of elements) {
        const label = el.label.trim();
        const item = label && parseRow(label, el);
        if (item) rows.push({ y: el.frame.y, item });
      }
      const unchanged = rows.length === previous.length &&
        rows.every((row, i) => rowDrift(previous[i], row, 0) < POSITION_TOLERANCE);
      if (rows.length && unchanged) break;

      for (const { item } of newRows(previous, rows, top, bottom, height)) {
        if (item.date) currentDate = item.date;
        if (item.isHeader) continue;
        if (item.date === null) item.date = currentDate;
        items.push(item);
        if (items.length >= limit) return { items, scrolls };
      }
      if (scrolls >= (maxScrolls || 0)) break;
      previous = rows;
      scrolls += 1;
      if (!root.scroll('down').screen_changed) break;
      root.sleep(delayMs);
    }
    return { items, scrolls };
  };
})(globalThis);
