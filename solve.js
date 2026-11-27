// diff-fast: a drop-in for makefun-diff 1.0.0 that answers exactly as it does,
// in less CPU time.
//
// Idea: the reference spends ~95% of its time in its Myers search, building one
// linked-list object per search cell. This module keeps the same search — the
// same order, the same deletion-first tie-break, the same snakes — but runs it
// over integer line ids in flat Int32Arrays, with one flat table of the
// furthest-reached x per (d, k) kept for the walk back, so no object is ever
// allocated per cell.
//
// Lines. A text is cut after every "\n" (the only separator; "\r" is part of
// its line); a last line with no "\n" is a line too. Two lines are equal only
// when they are the same code units, newline or its absence included. Interning
// maps each distinct line body to one positive id; a bare last line takes the
// negated id of its body, so a bare line never equals a line that ends in "\n"
// and two bare lines are equal exactly when their bodies are.
//
// The edit script. The common prefix of lines is kept, then the common suffix
// of the lines left. Between them, Myers's greedy search from the first lines:
// for d = 0, 1, 2, ... and each diagonal k = x - y from -d to d in steps of 2,
// the furthest point a path of d edits reaches on k is one old line past the
// furthest (d-1)-point on diagonal k - 1 (a deletion) or one new line past the
// furthest (d-1)-point on diagonal k + 1 (an insertion), whichever lies further
// into the old text, and the deletion when both reach the same point; a move
// past the end of either text is no candidate, no edge diagonal is pruned, and
// every run of lines equal in both is followed as far as it goes. The first
// path to reach both ends is the script.
//
// The patch. A first line "makefun-diff/1 old=N new=M hunks=H deleted=D
// inserted=I", then each hunk: "@ os ol ns nl" (os one more than the old lines
// before the hunk), then one line per line it covers: "=" and the line if kept,
// "-" if deleted, "+" if inserted. Each run of changes lists its deletions
// before its insertions and shows up to 3 kept lines before and after it, and
// two runs at most 6 kept lines apart share a hunk. A line that ends its text
// with no newline is written with one and followed by a line "%". Identical
// texts are the first line alone.
//
// Nothing is cached from one case to the next: every run() interns, searches
// and formats its own input alone. No network, no files, no timers, no
// randomness, no Date. The WASM kernel (Rust, wasm/myers.rs in this repo,
// embedded below as base64 and compiled once at import) diffs a whole case in
// one call; when it cannot be used, the JavaScript kernel below it answers
// instead, with the same output.

const FORMAT = 'makefun-diff/1';
const CONTEXT = 3;
const KEEP = 0;
const DELETE = 1;
const INSERT = 2;

// ---------------------------------------------------------------- WASM kernel

// The diff compiled to WebAssembly (Rust, wasm/myers.rs in this repo, built
// with: cargo build --release --target wasm32-unknown-unknown). It exports
// `memory`, `bump_alloc`, `bump_reset`, `diff_patch` and `diff_out_ptr` /
// `diff_out_len`: one call diffs two UTF-8 texts end to end (tokenize, intern,
// Myers, format) and leaves the patch bytes in linear memory. The module is
// compiled once, synchronously, at import; a failure to compile or instantiate
// it, or an input with lone surrogates (which have no UTF-8 encoding of their
// own), falls back to the JavaScript kernel below.
const WASM_B64 = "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";

let wasm = null;
try {
  const bytes = Uint8Array.from(atob(WASM_B64), (c) => c.charCodeAt(0));
  const mod = new WebAssembly.Module(bytes);
  const inst = new WebAssembly.Instance(mod, {});
  wasm = inst.exports;
} catch {
  wasm = null;
}

// ---------------------------------------------------------------- JS kernel

// The runs of the edit script of a[0..n] into b[0..m] (integer line ids), as a
// flat array [kind, count, kind, count, ...], in order. The search keeps one
// flat table V: V[d] starts at d*d and holds, at index k+d, the old lines
// consumed (x) by the furthest path of d edits on diagonal k after its snake
// (-1 where no path reaches). The walk back replays the same choice the
// search made at each level.
function myersRunsJs(a, b, n, m) {
  if (n === 0 && m === 0) return [];
  const vs = [];
  let x = 0;
  let y = 0;
  while (x < n && y < m && a[x] === b[y]) { x++; y++; }
  const v0 = new Int32Array(1);
  v0[0] = x;
  vs.push(v0);
  let D = -1;
  let kEnd = 0;
  if (x === n && y === m) {
    D = 0;
  } else {
    outer: for (let d = 1; d <= n + m; d++) {
      const prev = vs[d - 1];
      const cur = new Int32Array(2 * d + 1);
      vs.push(cur);
      const plen = prev.length;
      for (let k = -d; k <= d; k += 2) {
        const idx = k + d;
        const iDel = idx - 2;
        const iIns = idx;
        const vDel = iDel >= 0 && iDel < plen ? prev[iDel] : -1;
        const vIns = iIns >= 0 && iIns < plen ? prev[iIns] : -1;
        const canDel = vDel !== -1 && vDel < n;
        const canIns = vIns !== -1 && vIns - (k + 1) < m;
        if (!canDel && !canIns) { cur[idx] = -1; continue; }
        const xDel = canDel ? vDel + 1 : -1;
        const xIns = canIns ? vIns : -1;
        let xx;
        if (xDel >= xIns) xx = xDel; else xx = xIns;
        let yy = xx - k;
        while (xx < n && yy < m && a[xx] === b[yy]) { xx++; yy++; }
        cur[idx] = xx;
        if (xx === n && yy === m) { D = d; kEnd = k; break outer; }
      }
    }
  }
  if (D < 0) throw new Error('diff-fast: the search ended without reaching both ends');
  // Walk back from (n, m), replaying each level's choice from the table.
  const runs = [];
  let X = n;
  let Y = m;
  const push = (kind, count) => {
    if (count <= 0) return;
    if (runs.length >= 2 && runs[runs.length - 2] === kind) runs[runs.length - 1] += count;
    else runs.push(kind, count);
  };
  for (let d = D; d >= 1; d--) {
    const k = X - Y;
    const prev = vs[d - 1];
    const plen = prev.length;
    const idx = k + d;
    const xAfter = vs[d][idx];
    const iDel = idx - 2;
    const iIns = idx;
    const vDel = iDel >= 0 && iDel < plen ? prev[iDel] : -1;
    const vIns = iIns >= 0 && iIns < plen ? prev[iIns] : -1;
    const canDel = vDel !== -1 && vDel < n;
    const canIns = vIns !== -1 && vIns - (k + 1) < m;
    const xDel = canDel ? vDel + 1 : -1;
    const xIns = canIns ? vIns : -1;
    const del = xDel >= xIns;
    const xStep = del ? xDel : xIns;
    const yStep = xStep - k;
    push(KEEP, xAfter - xStep);
    if (del) { push(DELETE, 1); X = xStep - 1; Y = yStep; }
    else { push(INSERT, 1); X = xStep; Y = yStep - 1; }
  }
  push(KEEP, X);
  // Reverse the runs (they were collected from the end).
  const out = new Array(runs.length);
  for (let i = 0, j = runs.length - 2; i < runs.length; i += 2, j -= 2) {
    out[i] = runs[j];
    out[i + 1] = runs[j + 1];
  }
  return out;
}

// The runs of the edit script of a[0..n] into b[0..m] (integer line ids),
// as a flat array [kind, count, kind, count, ...]; kind 0 = keep, 1 = delete,
// 2 = insert. Used by the JavaScript path.
function myersRuns(a, b, n, m) {
  return myersRunsJs(a, b, n, m);
}

// ---------------------------------------------------------------- the patch

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();
// A lone surrogate has no UTF-8 encoding of its own (TextEncoder would fold
// it to U+FFFD, which could merge two different lines), so such inputs stay
// on the JavaScript path, where line equality is code-unit equality.
const HAS_SURROGATE = /[\uD800-\uDFFF]/;

/** The patch via the WASM kernel: encode both texts, diff, decode. */
function runWasm(oldText, newText) {
  const oldBytes = textEncoder.encode(oldText);
  const newBytes = textEncoder.encode(newText);
  wasm.bump_reset();
  const oldPtr = wasm.bump_alloc(oldBytes.length);
  const newPtr = wasm.bump_alloc(newBytes.length);
  const mem = wasm.memory.buffer;
  new Uint8Array(mem, oldPtr, oldBytes.length).set(oldBytes);
  new Uint8Array(mem, newPtr, newBytes.length).set(newBytes);
  wasm.diff_patch(oldPtr, oldBytes.length, newPtr, newBytes.length);
  return textDecoder.decode(new Uint8Array(wasm.memory.buffer, wasm.diff_out_ptr(), wasm.diff_out_len()));
}

/** make.fun's own patch of input.old into input.new. */
export function run(input) {
  if (input === null || typeof input !== 'object' || typeof input.old !== 'string' || typeof input.new !== 'string') {
    throw new TypeError('diff-fast: the input is { old, new }, two strings');
  }
  if (wasm !== null && !HAS_SURROGATE.test(input.old) && !HAS_SURROGATE.test(input.new)) {
    return runWasm(input.old, input.new);
  }
  return runJs(input);
}

/** make.fun's own patch of input.old into input.new, JavaScript kernel. */
function runJs(input) {
  const oldParts = input.old.split('\n');
  const newParts = input.new.split('\n');
  const n = oldParts.length - 1 + (oldParts[oldParts.length - 1] !== '' ? 1 : 0);
  const m = newParts.length - 1 + (newParts[newParts.length - 1] !== '' ? 1 : 0);

  // Intern each distinct line body once; a bare last line takes the negated
  // id of its body, so it never equals a line ending in "\n".
  const ids = new Map();
  let nextId = 1;
  const intern = (s) => {
    let id = ids.get(s);
    if (id === undefined) { id = nextId++; ids.set(s, id); }
    return id;
  };
  const a = new Int32Array(n);
  const b = new Int32Array(m);
  for (let i = 0; i < oldParts.length - 1; i++) a[i] = intern(oldParts[i]);
  if (oldParts[oldParts.length - 1] !== '') a[n - 1] = -intern(oldParts[oldParts.length - 1]);
  for (let i = 0; i < newParts.length - 1; i++) b[i] = intern(newParts[i]);
  if (newParts[newParts.length - 1] !== '') b[m - 1] = -intern(newParts[newParts.length - 1]);

  // The common prefix, then the common suffix of what is left.
  let prefix = 0;
  while (prefix < n && prefix < m && a[prefix] === b[prefix]) prefix++;
  let suffix = 0;
  while (suffix < n - prefix && suffix < m - prefix && a[n - 1 - suffix] === b[m - 1 - suffix]) suffix++;

  const mid = myersRuns(
    a.subarray(prefix, n - suffix), b.subarray(prefix, m - suffix),
    n - prefix - suffix, m - prefix - suffix,
  );
  // Full runs: prefix kept, the middle script, suffix kept.
  const runs = [];
  const push = (kind, count) => {
    if (count <= 0) return;
    if (runs.length >= 2 && runs[runs.length - 2] === kind) runs[runs.length - 1] += count;
    else runs.push(kind, count);
  };
  push(KEEP, prefix);
  for (let i = 0; i < mid.length; i += 2) push(mid[i], mid[i + 1]);
  push(KEEP, suffix);

  // The change runs: each a stretch of deletions and insertions between two
  // kept lines, at old line o and new line p.
  const changes = [];
  let o = 0;
  let p = 0;
  let deleted = 0;
  let inserted = 0;
  for (let i = 0; i < runs.length; i += 2) {
    const kind = runs[i];
    const count = runs[i + 1];
    if (kind === KEEP) { o += count; p += count; continue; }
    let c = changes[changes.length - 1];
    if (c === undefined || c.o + c.dels !== o || c.p + c.ins !== p) {
      c = { o, p, dels: 0, ins: 0 };
      changes.push(c);
    }
    if (kind === DELETE) { c.dels += count; o += count; deleted += count; }
    else { c.ins += count; p += count; inserted += count; }
  }

  // The hunks: change runs at most 2 * CONTEXT kept lines apart share one.
  const hunks = [];
  for (const c of changes) {
    const h = hunks[hunks.length - 1];
    const prev = h !== undefined ? h[h.length - 1] : undefined;
    if (prev !== undefined && c.o - (prev.o + prev.dels) <= 2 * CONTEXT) h.push(c);
    else hunks.push([c]);
  }

  // A line as the patch writes it: its op, the line, a newline, and "%" on a
  // line of its own when it had none. A line i of parts is a normal line when
  // i is not the last part; the last part is a line only when it is not empty,
  // and then it is bare.
  const written = (op, parts, i) => {
    if (i < parts.length - 1) return `${op}${parts[i]}\n`;
    return `${op}${parts[i]}\n%\n`;
  };
  const out = [`${FORMAT} old=${n} new=${m} hunks=${hunks.length} deleted=${deleted} inserted=${inserted}\n`];
  for (const h of hunks) {
    const first = h[0];
    const last = h[h.length - 1];
    const oldStart = Math.max(0, first.o - CONTEXT);
    const newStart = first.p - (first.o - oldStart);
    const after = Math.min(CONTEXT, n - (last.o + last.dels));
    const oldEnd = last.o + last.dels + after;
    const newEnd = last.p + last.ins + after;
    out.push(`@ ${oldStart + 1} ${oldEnd - oldStart} ${newStart + 1} ${newEnd - newStart}\n`);
    let at = oldStart;
    for (const c of h) {
      for (; at < c.o; at++) out.push(written('=', oldParts, at));
      for (let i = 0; i < c.dels; i++) out.push(written('-', oldParts, c.o + i));
      for (let i = 0; i < c.ins; i++) out.push(written('+', newParts, c.p + i));
      at = c.o + c.dels;
    }
    for (; at < oldEnd; at++) out.push(written('=', oldParts, at));
  }
  return out.join('');
}
