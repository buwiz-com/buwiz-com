// Refuses a built program that calls what Cloudflare does not have: the standard clock, threads and
// the like. Such a call builds without a word and stops the program when it runs, and clippy.toml
// sees only our own code. So this reads the built program and names every function that makes one.
import { readFileSync } from 'node:fs';

const REFUSED = [
  [/^std::time::(SystemTime|Instant)::now$/, 'the standard clock: use Outside::now'],
  [/^std::(thread|sys::thread)::.*\b(spawn|spawn_unchecked|spawn_scoped|sleep|sleep_until)\b/, 'threads'],
  [/^std::process::id$/, 'the number of the process'],
  [/^std::env::temp_dir$/, 'the folder for temporary files'],
];

// Functions that hold such a call and never reach it, each with the reason. The name is the function
// in the built program, which can be the one that a library was built into.
const NEVER_REACHED = [];

/** Reads the calls of every function: [{ name, calls: Set of names }]. */
function functionCalls(bytes) {
  let at = 0;
  const u8 = () => bytes[at++];
  const leb = () => { let value = 0, shift = 0, byte; do { byte = u8(); value += (byte & 127) * 2 ** shift; shift += 7; } while (byte & 128); return value; };
  const skipLeb = () => { while (u8() & 128); };
  const text = () => { const length = leb(), start = at; at += length; return Buffer.from(bytes.subarray(start, at)).toString(); };
  const memory = () => { if (leb() & 64) leb(); skipLeb(); };
  const names = new Map(), bodies = [];
  let imported = 0;
  at = 8;
  while (at < bytes.length) {
    const id = u8(), size = leb(), end = at + size;
    if (id === 2) {
      for (let n = leb(); n > 0; n--) {
        text(); text();
        const kind = u8();
        if (kind === 0) { imported++; leb(); }
        else if (kind === 1) { u8(); const flags = u8(); skipLeb(); if (flags & 1) skipLeb(); }
        else if (kind === 2) { const flags = u8(); skipLeb(); if (flags & 1) skipLeb(); }
        else if (kind === 3) { u8(); u8(); }
        else { u8(); leb(); }
      }
    } else if (id === 10) {
      for (let n = leb(); n > 0; n--) { const length = leb(); bodies.push([at, at + length]); at += length; }
    } else if (id === 0 && text() === 'name') {
      while (at < end) {
        const part = u8(), length = leb(), partEnd = at + length;
        if (part === 1) for (let n = leb(); n > 0; n--) { const index = leb(); names.set(index, text()); }
        at = partEnd;
      }
    }
    at = end;
  }
  if (!names.size) throw new Error('the program has no function names');
  // The hashes and type parameters say nothing here: std[99852f0363dbaf25]::time -> std::time
  const clean = (index) => (names.get(index) ?? `function ${index}`).replace(/\[[0-9a-f]{1,16}\]/g, '').replace(/::h[0-9a-f]{16}$/, '').replace(/^<([^<> ]+)>::/, '$1::');
  return bodies.map(([start, end], order) => {
    const calls = new Set();
    at = start;
    for (let n = leb(); n > 0; n--) { leb(); u8(); }
    while (at < end) {
      const op = u8();
      if (op === 0x10 || op === 0x12) calls.add(clean(leb()));
      else if (op === 0x02 || op === 0x03 || op === 0x04 || op === 0x06) skipLeb();
      else if (op === 0x0e) for (let n = leb() + 1; n > 0; n--) leb();
      else if (op === 0x11 || op === 0x13) { leb(); leb(); }
      else if (op === 0x1c) for (let n = leb(); n > 0; n--) u8();
      else if (op === 0x1f) { skipLeb(); for (let n = leb(); n > 0; n--) { if (u8() < 2) leb(); leb(); } }
      else if ([0x07, 0x08, 0x09, 0x0c, 0x0d, 0x18, 0x14, 0x15].includes(op) || (op >= 0x20 && op <= 0x26) || op === 0xd2) leb();
      else if (op >= 0x28 && op <= 0x3e) memory();
      else if (op === 0x3f || op === 0x40 || op === 0x41 || op === 0x42 || op === 0xd0) skipLeb();
      else if (op === 0x43) at += 4;
      else if (op === 0x44) at += 8;
      else if (op === 0xfc) { const more = leb(); if (more === 8 || more === 10 || more === 12 || more === 14) { leb(); leb(); } else if (more >= 9 && more <= 17) leb(); }
      else if (op === 0xfd) {
        const more = leb();
        if (more <= 11 || more === 92 || more === 93) memory();
        else if (more === 12 || more === 13) at += 16;
        else if (more >= 21 && more <= 34) at++;
        else if (more >= 84 && more <= 91) { memory(); at++; }
      } else if (op > 0xd6 || (op >= 0x45 && op <= 0xc4 ? false : ![0x00, 0x01, 0x05, 0x0a, 0x0b, 0x0f, 0x19, 0x1a, 0x1b, 0xd1, 0xd3, 0xd4, 0xd5, 0xd6].includes(op))) {
        throw new Error(`unknown instruction 0x${op.toString(16)} in ${clean(imported + order)}`);
      }
    }
    if (at !== end) throw new Error(`could not read ${clean(imported + order)}`);
    return { name: clean(imported + order), calls };
  });
}

const program = process.argv[2] ?? new URL('../../build/index_bg.wasm', import.meta.url);
const functions = functionCalls(readFileSync(program));
const found = functions.flatMap(({ name, calls }) => [...calls].flatMap((call) => {
  const refused = REFUSED.find(([pattern]) => pattern.test(call));
  return refused && !NEVER_REACHED.some(([pattern]) => pattern.test(name)) ? [`${name}\n    calls ${call}: Workers do not have ${refused[1]}`] : [];
}));
console.log(found.length ? `${found.join('\n')}\nThis stops the program on Workers when it runs.` : `${functions.length} functions read, none calls what Workers do not have`);
process.exit(found.length ? 1 : 0);
