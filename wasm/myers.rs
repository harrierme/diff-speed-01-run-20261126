// myers.rs — the Myers kernel of diff-fast, compiled to WebAssembly.
//
// What it does, end to end, for one case ({ old, new } as UTF-8 bytes):
// tokenize both texts into lines, intern each distinct line to one integer id,
// trim the common prefix and suffix, run Myers's greedy search (the same
// order, the same deletion-first tie-break, the same snakes as makefun-diff
// 1.0.0) over the middle slices, walk the search table back into the edit
// script, and format the makefun-diff patch into an output buffer.
//
// Line identity is exact byte equality of the line's bytes, newline included:
// a line is the bytes up to and including its "\n", and a last line with no
// "\n" is a line too. Byte equality is code-unit equality for every string
// without lone surrogates (UTF-8 is injective there); the JavaScript caller
// keeps inputs with lone surrogates on its own path.
//
// No imports, no allocator beyond the bump allocator below (all memory is
// transient per call; the caller resets the bump before each call), no I/O.

#![no_std]
extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::arch::wasm32::{memory_grow, memory_size};
use core::panic::PanicInfo;
use core::ptr;

// ---------------------------------------------------------------- bump heap

struct Bump;
static mut BUMP_POS: usize = 0;

unsafe fn heap_base() -> usize {
    extern "C" {
        static __heap_base: u8;
    }
    &__heap_base as *const u8 as usize
}

unsafe impl GlobalAlloc for Bump {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let align = layout.align().max(16);
        let mut pos = BUMP_POS;
        if pos == 0 {
            pos = heap_base();
        }
        pos = (pos + align - 1) & !(align - 1);
        let end = pos + layout.size();
        let have = memory_size(0) * 65536;
        if end > have {
            let need = (end - have + 65535) / 65536;
            // Grow in 16 MiB chunks: the search table grows level by level,
            // and a grow per level would cost a syscall-like round trip each.
            let grow = need.max(256);
            if memory_grow(0, grow) == usize::MAX {
                return ptr::null_mut();
            }
        }
        BUMP_POS = end;
        pos as *mut u8
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOC: Bump = Bump;

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

/// Reserve n bytes of linear memory; the caller copies the inputs there.
#[no_mangle]
pub extern "C" fn bump_alloc(n: usize) -> *mut u8 {
    unsafe { ALLOC.alloc(Layout::from_size_align(n.max(1), 16).unwrap()) }
}

/// Forget every bump allocation made since the last reset.
#[no_mangle]
pub extern "C" fn bump_reset() {
    unsafe {
        BUMP_POS = 0;
    }
}

// ---------------------------------------------------------------- output

static mut OUT_PTR: *mut u8 = ptr::null_mut();
static mut OUT_LEN: usize = 0;

/// The patch bytes written by the last diff_patch call.
#[no_mangle]
pub extern "C" fn diff_out_ptr() -> *mut u8 {
    unsafe { OUT_PTR }
}

/// Their length.
#[no_mangle]
pub extern "C" fn diff_out_len() -> usize {
    unsafe { OUT_LEN }
}

// ---------------------------------------------------------------- tokenize

struct Lines<'a> {
    /// (start, end) byte ranges; end includes the "\n" when the line has one.
    ranges: Vec<(u32, u32)>,
    /// The last line ends the text with no newline.
    bare_last: bool,
    buf: &'a [u8],
}

fn tokenize(buf: &[u8]) -> Lines<'_> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    let mut start: u32 = 0;
    let mut i: usize = 0;
    while i < buf.len() {
        if buf[i] == b'\n' {
            ranges.push((start, (i + 1) as u32));
            start = (i + 1) as u32;
        }
        i += 1;
    }
    let bare_last = (start as usize) < buf.len();
    if bare_last {
        ranges.push((start, buf.len() as u32));
    }
    Lines { ranges, bare_last, buf }
}

// ---------------------------------------------------------------- interning

// FNV-1a over 8-byte chunks, then the tail: fast enough for ~40-byte lines,
// and exact equality is always re-checked on a hash hit.
fn hash_bytes(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut chunks = b.chunks_exact(8);
    for c in &mut chunks {
        h ^= u64::from_le_bytes(c.try_into().unwrap());
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    for &x in chunks.remainder() {
        h ^= x as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    h | 1 // never zero: zero marks an empty slot
}

#[derive(Clone, Copy)]
struct Slot {
    hash: u64,
    len: u32,
    buf: u8, // 0 = old, 1 = new
    start: u32,
    id: u32,
}

struct Intern<'a> {
    table: Vec<Slot>,
    mask: usize,
    next_id: u32,
    old: &'a [u8],
    new: &'a [u8],
}

impl<'a> Intern<'a> {
    fn with_capacity(old: &'a [u8], new: &'a [u8], lines: usize) -> Self {
        let mut cap = 16usize;
        while cap < (lines + 1) * 2 {
            cap *= 2;
        }
        Intern {
            table: vec![Slot { hash: 0, len: 0, buf: 0, start: 0, id: 0 }; cap],
            mask: cap - 1,
            next_id: 1,
            old,
            new,
        }
    }

    fn bytes_of(&self, buf: u8, start: u32, len: u32) -> &[u8] {
        let b = if buf == 0 { self.old } else { self.new };
        &b[start as usize..(start + len) as usize]
    }

    fn intern(&mut self, buf: u8, start: u32, end: u32) -> u32 {
        let blen = (end - start) as usize;
        let h = hash_bytes(self.bytes_of(buf, start, blen as u32));
        let mut i = (h as usize) & self.mask;
        loop {
            let slot = self.table[i];
            if slot.hash == 0 {
                let id = self.next_id;
                self.next_id += 1;
                self.table[i] = Slot { hash: h, len: blen as u32, buf, start, id };
                return id;
            }
            if slot.hash == h
                && slot.len == blen as u32
                && self.bytes_of(slot.buf, slot.start, slot.len) == self.bytes_of(buf, start, blen as u32)
            {
                return slot.id;
            }
            i = (i + 1) & self.mask;
        }
    }
}

// ---------------------------------------------------------------- Myers

const KEEP: u8 = 0;
const DELETE: u8 = 1;
const INSERT: u8 = 2;

/// The edit script of a[0..n] into b[0..m] as (kind, count) runs, in order.
/// The search keeps one table per d, packed: vs[d] holds d+1 entries, one per
/// diagonal k = -d, -d+2, ..., d, at index (k+d)/2, the old lines consumed by
/// the furthest path of d edits on that diagonal after its snake (-1 where no
/// path reaches). The walk back replays the choice the search made at each
/// level: deletion when the deletion candidate reaches at least as far into
/// the old text as the insertion candidate.
///
/// Speed: the packed layout halves the table (one entry per diagonal, no
/// unused cells), and the tail carries the insertion candidate over as the
/// next cell's deletion candidate, so the sweep reads one table cell per
/// diagonal instead of two.
fn myers(a: &[u32], b: &[u32]) -> Vec<(u8, u32)> {
    let n = a.len() as i32;
    let m = b.len() as i32;
    if n == 0 && m == 0 {
        return Vec::new();
    }
    let mut vs: Vec<Vec<i32>> = Vec::new();
    let mut x: i32 = 0;
    let mut y: i32 = 0;
    while x < n && y < m && a[x as usize] == b[y as usize] {
        x += 1;
        y += 1;
    }
    vs.push(vec![x]);
    let mut d_found: i32 = 0;
    let mut done_idx: usize = 0;
    if x != n || y != m {
        let mut done = false;
        let mut d: i32 = 1;
        while d <= n + m && !done {
            let prev = &vs[(d - 1) as usize];
            let plen = prev.len() as i32; // d
            // Uninitialized: every cell the walk back can read is written by
            // the sweep below (unreachable cells as -1), and the cells past
            // an early break are filled in after it. Skipping the -1 fill
            // saves one full-table memset per level.
            let mut cur: Vec<i32> = Vec::with_capacity((d + 1) as usize);
            unsafe { cur.set_len((d + 1) as usize) };
            let prev_ptr = prev.as_ptr();
            let cur_ptr = cur.as_mut_ptr();
            // One cell: choose the candidate, follow its snake, store the
            // furthest x, and stop the search when both ends are reached.
            // `vdel`/`vins` are the (d-1)-table values on diagonals k-1/k+1.
            macro_rules! cell {
                ($j:expr, $k:expr, $vdel:expr, $vins:expr) => {{
                    let j = $j;
                    let k = $k;
                    let vdel = $vdel;
                    let vins = $vins;
                    let can_del = vdel != -1 && vdel < n;
                    let can_ins = vins != -1 && vins - (k + 1) < m;
                    if can_del || can_ins {
                        let xdel = if can_del { vdel + 1 } else { -1 };
                        let xins = if can_ins { vins } else { -1 };
                        let mut xx = if xdel >= xins { xdel } else { xins };
                        let mut yy = xx - k;
                        while xx < n && yy < m && unsafe { *a.get_unchecked(xx as usize) } == unsafe { *b.get_unchecked(yy as usize) } {
                            xx += 1;
                            yy += 1;
                        }
                        unsafe { *cur_ptr.add(j) = xx; }
                        if xx == n && yy == m {
                            d_found = d;
                            done_idx = j;
                            done = true;
                        }
                    } else {
                        unsafe { *cur_ptr.add(j) = -1; }
                    }
                }};
            }
            // The first diagonal (j = 0, k = -d) has no deletion candidate.
            cell!(0, -d, -1, if plen > 0 { unsafe { *prev_ptr } } else { -1 });
            // The tail, scalar, carrying the insertion candidate over as the
            // next cell's deletion candidate (one table load per cell).
            if !done {
                let mut jj = 1usize;
                let mut vdel = if jj >= 1 {
                    unsafe { *prev_ptr.add(jj - 1) }
                } else {
                    -1
                };
                let mut vins = if (jj as i32) < plen {
                    unsafe { *prev_ptr.add(jj) }
                } else {
                    -1
                };
                while jj <= d as usize {
                    let k = 2 * jj as i32 - d;
                    cell!(jj, k, vdel, vins);
                    if done {
                        break;
                    }
                    vdel = vins;
                    vins = if (jj as i32) + 1 < plen {
                        unsafe { *prev_ptr.add(jj + 1) }
                    } else {
                        -1
                    };
                    jj += 1;
                }
            }
            if done {
                // Fill the cells past the break so no uninitialized slot is
                // ever read (the walk back only reads the reaching cell).
                let mut t = done_idx + 1;
                while t < cur.len() {
                    cur[t] = -1;
                    t += 1;
                }
            }
            vs.push(cur);
            d += 1;
        }
        if !done {
            // Unreachable: d = n + m always reaches both ends.
            core::arch::wasm32::unreachable();
        }
    }
    // Walk back from (n, m). The packed index of diagonal k at level d is
    // (k + d) / 2; the (d-1)-candidates sit at that index minus one (deletion)
    // and at that index (insertion).
    let mut runs: Vec<(u8, u32)> = Vec::new();
    let mut push = |runs: &mut Vec<(u8, u32)>, kind: u8, count: u32| {
        if count == 0 {
            return;
        }
        if let Some(last) = runs.last_mut() {
            if last.0 == kind {
                last.1 += count;
                return;
            }
        }
        runs.push((kind, count));
    };
    let mut x_end = n;
    let mut y_end = m;
    let mut d = d_found;
    while d >= 1 {
        let k = x_end - y_end;
        let prev = &vs[(d - 1) as usize];
        let plen = prev.len() as i32;
        let j = ((k + d) / 2) as usize;
        let x_after = vs[d as usize][j];
        let vdel = if j >= 1 {
            unsafe { *prev.get_unchecked(j - 1) }
        } else {
            -1
        };
        let vins = if (j as i32) < plen {
            unsafe { *prev.get_unchecked(j) }
        } else {
            -1
        };
        let can_del = vdel != -1 && vdel < n;
        let can_ins = vins != -1 && vins - (k + 1) < m;
        let xdel = if can_del { vdel + 1 } else { -1 };
        let xins = if can_ins { vins } else { -1 };
        let del = xdel >= xins;
        let x_step = if del { xdel } else { xins };
        let y_step = x_step - k;
        push(&mut runs, KEEP, (x_after - x_step) as u32);
        if del {
            push(&mut runs, DELETE, 1);
            x_end = x_step - 1;
            y_end = y_step;
        } else {
            push(&mut runs, INSERT, 1);
            x_end = x_step;
            y_end = y_step - 1;
        }
        d -= 1;
    }
    push(&mut runs, KEEP, x_end as u32);
    runs.reverse();
    runs
}

// ---------------------------------------------------------------- format

fn write_u32(out: &mut Vec<u8>, mut v: u32) {
    let mut tmp = [0u8; 10];
    let mut i = 10;
    loop {
        i -= 1;
        tmp[i] = b'0' + (v % 10) as u8;
        v /= 10;
        if v == 0 {
            break;
        }
    }
    out.extend_from_slice(&tmp[i..]);
}

/// Append the patch for old/new (already tokenized) and its runs to out.
fn format_patch(old: &Lines, new: &Lines, runs: &[(u8, u32)], out: &mut Vec<u8>) {
    let n = old.ranges.len() as u32;
    let m = new.ranges.len() as u32;
    // Change runs: stretches of deletions/insertions between kept lines.
    let mut changes: Vec<(u32, u32, u32, u32)> = Vec::new(); // (o, p, dels, ins)
    let mut o: u32 = 0;
    let mut p: u32 = 0;
    let mut deleted: u32 = 0;
    let mut inserted: u32 = 0;
    for &(kind, count) in runs {
        if kind == KEEP {
            o += count;
            p += count;
            continue;
        }
        let need_new = match changes.last() {
            None => true,
            Some(&(co, cp, dels, ins)) => co + dels != o || cp + ins != p,
        };
        if need_new {
            changes.push((o, p, 0, 0));
        }
        let c = changes.last_mut().unwrap();
        if kind == DELETE {
            c.2 += count;
            o += count;
            deleted += count;
        } else {
            c.3 += count;
            p += count;
            inserted += count;
        }
    }
    // Hunks: change runs at most 2 * CONTEXT kept lines apart share one.
    const CONTEXT: u32 = 3;
    let mut hunks: Vec<Vec<(u32, u32, u32, u32)>> = Vec::new();
    for &c in &changes {
        let merge = match hunks.last() {
            Some(h) => {
                let prev = h[h.len() - 1];
                c.0 - (prev.0 + prev.2) <= 2 * CONTEXT
            }
            None => false,
        };
        if merge {
            hunks.last_mut().unwrap().push(c);
        } else {
            hunks.push(vec![c]);
        }
    }
    out.extend_from_slice(b"makefun-diff/1 old=");
    write_u32(out, n);
    out.extend_from_slice(b" new=");
    write_u32(out, m);
    out.extend_from_slice(b" hunks=");
    write_u32(out, hunks.len() as u32);
    out.extend_from_slice(b" deleted=");
    write_u32(out, deleted);
    out.extend_from_slice(b" inserted=");
    write_u32(out, inserted);
    out.push(b'\n');
    for h in &hunks {
        let first = h[0];
        let last = h[h.len() - 1];
        let old_start = first.0.saturating_sub(CONTEXT);
        let new_start = first.1 - (first.0 - old_start);
        let after = CONTEXT.min(n - (last.0 + last.2));
        let old_end = last.0 + last.2 + after;
        let new_end = last.1 + last.3 + after;
        out.extend_from_slice(b"@ ");
        write_u32(out, old_start + 1);
        out.push(b' ');
        write_u32(out, old_end - old_start);
        out.push(b' ');
        write_u32(out, new_start + 1);
        out.push(b' ');
        write_u32(out, new_end - new_start);
        out.push(b'\n');
        let mut at = old_start;
        for &c in h {
            while at < c.0 {
                out.push(b'=');
                let (s, e) = old.ranges[at as usize];
                out.extend_from_slice(&old.buf[s as usize..e as usize]);
                if at as usize == old.ranges.len() - 1 && old.bare_last {
                    out.extend_from_slice(b"\n%\n");
                }
                at += 1;
            }
            for i in 0..c.2 {
                out.push(b'-');
                let (s, e) = old.ranges[(c.0 + i) as usize];
                out.extend_from_slice(&old.buf[s as usize..e as usize]);
                if (c.0 + i) as usize == old.ranges.len() - 1 && old.bare_last {
                    out.extend_from_slice(b"\n%\n");
                }
            }
            for i in 0..c.3 {
                out.push(b'+');
                let (s, e) = new.ranges[(c.1 + i) as usize];
                out.extend_from_slice(&new.buf[s as usize..e as usize]);
                if (c.1 + i) as usize == new.ranges.len() - 1 && new.bare_last {
                    out.extend_from_slice(b"\n%\n");
                }
            }
            at = c.0 + c.2;
        }
        while at < old_end {
            out.push(b'=');
            let (s, e) = old.ranges[at as usize];
            out.extend_from_slice(&old.buf[s as usize..e as usize]);
            if at as usize == old.ranges.len() - 1 && old.bare_last {
                out.extend_from_slice(b"\n%\n");
            }
            at += 1;
        }
    }
}

// ---------------------------------------------------------------- entry

/// Diff old[0..old_len] into new[0..new_len] (UTF-8 bytes) and leave the
/// patch in the output buffer (see diff_out_ptr / diff_out_len).
#[no_mangle]
pub extern "C" fn diff_patch(
    old_ptr: *const u8,
    old_len: usize,
    new_ptr: *const u8,
    new_len: usize,
) {
    let old_buf = unsafe { core::slice::from_raw_parts(old_ptr, old_len) };
    let new_buf = unsafe { core::slice::from_raw_parts(new_ptr, new_len) };
    let old = tokenize(old_buf);
    let new = tokenize(new_buf);
    let mut intern = Intern::with_capacity(old_buf, new_buf, old.ranges.len() + new.ranges.len());
    let mut a: Vec<u32> = Vec::with_capacity(old.ranges.len());
    for &(s, e) in &old.ranges {
        a.push(intern.intern(0, s, e));
    }
    let mut b: Vec<u32> = Vec::with_capacity(new.ranges.len());
    for &(s, e) in &new.ranges {
        b.push(intern.intern(1, s, e));
    }
    let n = a.len();
    let m = b.len();
    let mut prefix = 0usize;
    while prefix < n && prefix < m && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix < n - prefix && suffix < m - prefix && a[n - 1 - suffix] == b[m - 1 - suffix] {
        suffix += 1;
    }
    let mid = myers(&a[prefix..n - suffix], &b[prefix..m - suffix]);
    let mut runs: Vec<(u8, u32)> = Vec::new();
    let mut push = |runs: &mut Vec<(u8, u32)>, kind: u8, count: u32| {
        if count == 0 {
            return;
        }
        if let Some(last) = runs.last_mut() {
            if last.0 == kind {
                last.1 += count;
                return;
            }
        }
        runs.push((kind, count));
    };
    push(&mut runs, KEEP, prefix as u32);
    for &(kind, count) in &mid {
        push(&mut runs, kind, count);
    }
    push(&mut runs, KEEP, suffix as u32);
    let mut out: Vec<u8> = Vec::new();
    format_patch(&old, &new, &runs, &mut out);
    unsafe {
        OUT_PTR = out.as_mut_ptr();
        OUT_LEN = out.len();
    }
    core::mem::forget(out);
}
