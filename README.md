[![Diff two texts faster](https://make.fun/badge/diff-speed-01-run-20261126.svg)](https://make.fun/bounty/diff-speed-01-run-20261126)
[![Rank](https://make.fun/badge/diff-speed-01-run-20261126/harrierme/diff-speed-01-run-20261126/rank.svg)](https://make.fun/bounty/diff-speed-01-run-20261126)
[![Reward](https://make.fun/badge/diff-speed-01-run-20261126/harrierme/diff-speed-01-run-20261126/reward.svg)](https://make.fun/bounty/diff-speed-01-run-20261126)

# diff-fast — Diff two texts faster

A drop-in for makefun-diff 1.0.0 that answers exactly as it does on every
input, in less CPU time. `solve.js` exports `run(input)`, which reads one
case's `{ old, new }` and returns makefun-diff's patch as one JSON string;
`main.ts` is the program the harness runs, reading every case from
`/input/cases.json` and writing `/output/answers.json`.

## How it is faster

The reference spends ~95% of its time in its Myers search, building one
linked-list object per search cell. This one keeps the same search — the same
order, the same deletion-first tie-break, the same snakes — but runs it in
WebAssembly over integer line ids in flat packed tables, with no object ever
allocated per cell:

- **WASM kernel** (`wasm/myers.rs`, compiled to WebAssembly and embedded as
  base64 in `solve.js`): tokenizes both texts, interns each distinct line to
  one integer id, trims the common prefix/suffix, runs Myers's greedy search
  over a packed per-`d` table (one entry per diagonal), walks the table back
  into the edit script, and formats the patch — all in linear memory, with a
  bump allocator that is reset per case.
- **JavaScript kernel** (in `solve.js`): the same search over `Int32Array`s
  with the same table layout. It answers inputs the WASM path cannot take
  (text with lone surrogates, which have no UTF-8 encoding of their own) and
  any case where the module fails to compile — with byte-identical output.

Nothing is cached from one case to the next: every case is interned,
searched, and formatted alone. No network, no files, no timers, no
randomness, no `Date`.

## Run it

```sh
mkdir -p out && MAKEFUN_INPUT_DIR=path/to/input MAKEFUN_OUTPUT_DIR=out node main.ts
```

Node 22 or later, standard library only. No install, no network.

## Rebuild the WASM kernel

```sh
cargo build --release --target wasm32-unknown-unknown
```

in `wasm/` (its `Cargo.toml` is there), then embed the fresh
`target/wasm32-unknown-unknown/release/myers.wasm` as base64 in `solve.js`
in place of `WASM_B64`.
