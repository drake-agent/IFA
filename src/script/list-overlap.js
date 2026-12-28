// Read pages of { y, h, item } rows in display order. This assumes Toss transactions,
// Toss accounts and Coupang orders keep their relative order while scrolling.
// Toss accounts use 'name' as stableKey when a balance changes in place.
globalThis.createListReader = function (topY, stableKey) {
  'use strict';
  let previous = [];
  let steps = 1;
  let lastDate = null;
  // Rows that may repeat ones already read. A later page with certainly new rows shows
  // that the list moved and releases them; they are dropped when the reading ends first.
  let held = [];

  function sameItem({ item: a }, { item: b }) {
    return a.rawLabel === b.rawLabel && (b.date === null || a.date === b.date);
  }

  function sameKey({ item: a }, { item: b }) {
    return stableKey && a[stableKey] != null && a[stableKey] === b[stableKey];
  }

  function uniqueKey(entry, rows) {
    return [previous, rows].every((page) => page.filter((o) => sameKey(entry, o)).length === 1);
  }

  function candidateShifts(rows, maxShift) {
    const shifts = [0];
    for (const prev of previous) {
      for (const row of rows) {
        const dy = prev.y - row.y;
        if (Math.abs(dy) > maxShift || !(sameItem(prev, row) || (sameKey(prev, row) && uniqueKey(row, rows)))) continue;
        if (!shifts.includes(dy)) shifts.push(dy);
      }
    }
    return shifts;
  }

  function align(rows, shift, maxShift) {
    const matches = new Map();
    const used = new Set();
    let flexed = 0;
    let gapFlexed = 0;
    function pair(distance, tolerance, same) {
      for (const row of rows) {
        if (matches.has(row)) continue;
        const prev = previous.find((p) =>
          !used.has(p) && Math.abs(p.y - row.y - distance) < tolerance && same(p, row));
        if (prev) {
          matches.set(row, prev);
          used.add(prev);
        }
      }
    }

    pair(shift, 4, (p, row) => sameItem(p, row) && Math.abs(p.y - row.y) <= maxShift);
    // A resized row moves the rows below it together. Extend that block upward
    // only through consecutive, identical items on both pages.
    if (shift > 0 && matches.size >= 1) {
      for (let i = rows.length - 2; i >= 0; i--) {
        const row = rows[i];
        const below = matches.get(rows[i + 1]);
        if (!below || matches.has(row)) continue;
        const prev = previous[previous.indexOf(below) - 1];
        if (!prev || used.has(prev) || !sameItem(prev, row)) continue;
        const rowShift = prev.y - row.y;
        if (rowShift <= 0 || rowShift > maxShift) continue;
        const gapDelta = (rows[i + 1].y - row.y) - (below.y - prev.y);
        const heightDelta = row.h != null && prev.h != null ? row.h - prev.h : null;
        const fitsHeight = heightDelta !== null && Math.abs(gapDelta - heightDelta) < 4;
        const fitsDistinct = !sameItem(prev, below) && Math.abs(gapDelta) <= 24 && Math.abs(rowShift - shift) <= 24;
        if (!fitsHeight && !fitsDistinct) continue;
        matches.set(row, prev);
        used.add(prev);
        flexed++;
        if (!fitsHeight) gapFlexed++;
      }
    }
    // One exact pair anchors a forward scroll. A rebound needs two.
    let anchored = used.size >= (shift < 0 ? 2 : 1);
    if (stableKey) {
      const uniqueUnmatched = (entry) =>
        previous.filter((o) => !used.has(o) && sameKey(entry, o)).length === 1 &&
        rows.filter((o) => !matches.has(o) && sameKey(entry, o)).length === 1;
      pair(shift, 4, (p, row) => sameKey(p, row) && Math.abs(p.y - row.y) <= maxShift && uniqueUnmatched(p));
      // Two distinct account names unique on both pages can also establish the shift when balances change.
      anchored ||= Array.from(used).filter((p) => uniqueKey(p, rows)).length >= 2;
    }
    if (!anchored) return null;
    if (shift !== 0) {
      // A fixed bar may overlap an edge, but cannot cross the entire moving block.
      const moving = Array.from(matches);
      pair(0, 2, (p, row) => sameItem(p, row) &&
        !moving.some(([, prev]) => sameItem(prev, row)) &&
        !moving.every(([curr, prev]) => p.y < prev.y && row.y > curr.y) &&
        !moving.every(([curr, prev]) => p.y > prev.y && row.y < curr.y));
    }
    return { matches, used, flexed, gapFlexed };
  }

  function lexLess(a, b) {
    for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return a[i] < b[i];
    return false;
  }

  function matchPage(rows, height, lastHeaderDate) {
    if (!previous.length || !rows.length) return { matches: new Map(), shift: 0, explained: false };
    const step = steps * 0.36 * height; // geometry::scroll_step, with 1% of the screen for rounding per step
    const slack = steps * 0.01 * height;
    const maxShift = step + slack;
    const stationary = align(rows, 0, maxShift) ?? { matches: new Map(), used: new Set(), flexed: 0, gapFlexed: 0 };
    const repeated = stationary.matches.size === previous.length;
    // Across a blank reading, an unchanged page gives no evidence of how far either scroll went.
    const expectedShift = steps > 1 && repeated && rows.length === previous.length ? 0 : step;
    // With no known top edge, the first row marks where the list becomes visible.
    const visibleTop = topY || rows[0].y;
    const last = rows[rows.length - 1];
    let maxGap = 0;
    for (const page of [previous, rows]) {
      for (let i = 1; i < page.length; i++) maxGap = Math.max(maxGap, page[i].y - page[i - 1].y);
    }
    const roomBelow = maxGap > 0 && last.y + maxGap <= previous[previous.length - 1].y &&
      (lastHeaderDate === null || last.item.date === lastHeaderDate);
    let best;
    let bestScore;
    let explained = false;
    for (const shift of candidateShifts(rows, maxShift)) {
      const aligned = shift === 0 ? stationary : align(rows, shift, maxShift);
      if (!aligned) continue;
      const { matches, used, flexed, gapFlexed } = aligned;
      // Equal rows can fit both new repeats and a movement, forward or zero,
      // that explains the whole page as already read.
      explained ||= !flexed && shift >= 0 &&
        rows.every((row) => matches.has(row) && sameItem(matches.get(row), row)) &&
        previous.every((prev) => used.has(prev) || prev.y - shift < visibleTop);

      // A rebound must leave fewer visible holes than a forward scroll.
      // Rows pushed past the bottom of the list are outside the overlap.
      let gaps = 0;
      let intrusion = 0;
      for (const prev of previous) {
        if (used.has(prev)) continue;
        const y = prev.y - shift;
        if (shift < 0 && y > last.y) continue;
        if (y >= rows[0].y) gaps++;
        intrusion = Math.max(intrusion, y - topY);
      }
      // Only rows below the first match could have entered from the bottom.
      const first = rows.findIndex((row) => matches.has(row));
      const premature = rows.some((row, i) => i > first && !matches.has(row) && row.y + shift < height);
      // When every old row appears to repeat in place, a clean full step can
      // explain the same pattern with the outgoing rows hidden above the list.
      const distance = Math.abs(expectedShift - shift);
      if (repeated && !gaps && !premature && distance <= slack) intrusion = 0;
      // With blank space where another row previously fit and a single height-resized row
      // (not a gap-only flex match), prefer a scroll that accounts for every visible row,
      // unless a resized full-step scroll already lands within expectedShift slack.
      const atEnd = roomBelow && !gapFlexed && flexed === 1 && shift > 0 && matches.size === rows.length;
      const resizedStep = !gapFlexed && flexed === 1 && distance <= slack;
      const score = [gaps, Number(shift < 0), intrusion, Number(premature), Number(!(atEnd || resizedStep)), flexed, distance];
      if (!bestScore || lexLess(score, bestScore)) {
        bestScore = score;
        best = { matches, shift };
      }
    }
    return { ...best, explained };
  }

  function newItems(rows, height, lastHeaderDate = null) {
    const { matches, shift, explained } = matchPage(rows, height, lastHeaderDate);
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
    if (!items.length) return [];
    held.push(...items);
    if (explained) return [];
    const confirmed = held;
    held = [];
    return confirmed;
  }

  newItems.isHolding = () => held.length > 0;
  return newItems;
};
