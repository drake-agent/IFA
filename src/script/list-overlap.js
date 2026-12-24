// Read pages of { y, item } rows in display order. This assumes Toss transactions,
// Toss accounts and Coupang orders keep their relative order while scrolling.
// Toss accounts use 'name' as stableKey when a balance changes in place.
globalThis.createListReader = function (topY, stableKey) {
  'use strict';
  let previous = [];
  let steps = 1;
  let lastDate = null;

  function sameItem(a, b) {
    return a.rawLabel === b.rawLabel && (b.date === null || a.date === b.date);
  }

  function candidateShifts(rows, maxShift) {
    const shifts = [0];
    for (const prev of previous) {
      for (const row of rows) {
        const dy = prev.y - row.y;
        if (Math.abs(dy) > maxShift || !sameItem(prev.item, row.item)) continue;
        if (!shifts.some((shift) => Math.abs(dy - shift) < 4)) shifts.push(dy);
      }
    }
    return shifts;
  }

  function align(rows, shift) {
    const matches = new Map();
    const used = new Set();
    function pair(distance, tolerance, same) {
      for (const row of rows) {
        if (matches.has(row)) continue;
        const prev = previous.find((p) =>
          !used.has(p) && Math.abs(p.y - row.y - distance) < tolerance && same(p.item, row.item));
        if (prev) {
          matches.set(row, prev);
          used.add(prev);
        }
      }
    }

    // First claim exact moving pairs. A name or label already moving in the
    // block can repeat at the same y without being a live update or a fixed bar.
    pair(shift, 4, sameItem);
    // A single row moving down, even beside a fixed bar, cannot establish a rebound.
    if (shift < 0 && used.size < 2) return null;
    const moving = Array.from(used, (row) => row.item);
    if (stableKey && moving.length >= 2) {
      pair(shift, 4, (a, b) => a[stableKey] != null && a[stableKey] === b[stableKey] &&
        !moving.some((item) => item[stableKey] === a[stableKey]));
    }
    if (shift !== 0) {
      pair(0, 2, (a, b) => sameItem(a, b) && !moving.some((item) => sameItem(item, b)));
    }
    return { matches, used };
  }

  function lexLess(a, b) {
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return a[i] < b[i];
    return false;
  }

  function matchPage(rows, height) {
    if (!previous.length || !rows.length) return { matches: new Map(), shift: 0 };
    const step = steps * 0.36 * height; // geometry::scroll_step, with 1% of the screen for rounding per step
    let best;
    let bestScore;
    const maxShift = step + steps * 0.01 * height;
    for (const shift of candidateShifts(rows, maxShift)) {
      const aligned = align(rows, shift);
      if (!aligned) continue;
      const { matches, used } = aligned;
      if (shift === 0 && matches.size === previous.length && matches.size === rows.length &&
          rows.every((row) => Math.abs(matches.get(row).y - row.y) < 2)) return { matches, shift };

      // A rebound must leave fewer visible holes than a forward scroll.
      // Rows pushed past the bottom of the list are outside the overlap.
      let gaps = 0;
      let intrusion = 0;
      for (const prev of previous) {
        if (used.has(prev)) continue;
        const y = prev.y - shift;
        if (shift < 0 && y > rows[rows.length - 1].y) continue;
        if (y >= rows[0].y) gaps++;
        intrusion = Math.max(intrusion, y - topY);
      }
      // Only rows below the first match could have entered from the bottom.
      const first = rows.findIndex((row) => matches.has(row));
      const premature = rows.some((row, i) => i > first && !matches.has(row) && row.y + shift < height);
      const score = [gaps, Number(shift < 0), intrusion, Number(premature), Math.abs(step - shift)];
      if (!bestScore || lexLess(score, bestScore)) {
        bestScore = score;
        best = { matches, shift };
      }
    }
    return best;
  }

  return function newItems(rows, height, lastHeaderDate = null) {
    const { matches, shift } = matchPage(rows, height);
    steps = rows.length ? 1 : previous.length ? steps + 1 : 1;
    // A rebound reveals no new rows. Keep the furthest page and its date.
    if (shift < 0) return [];
    const items = [];
    for (const row of rows) {
      const prev = matches.get(row);
      const item = row.item;
      if (item.date === null) item.date = prev ? prev.item.date : lastDate;
      if (item.date != null) lastDate = item.date;
      if (!prev) items.push(item);
    }
    if (lastHeaderDate !== null) lastDate = lastHeaderDate;
    if (rows.length) previous = rows;
    return items;
  };
};
