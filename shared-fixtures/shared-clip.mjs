// Makes shared-clip.json: `node shared-fixtures/shared-clip.mjs`. It always writes the same bytes.
// Everything in it is made up, so that the recorder's locking and the page's unlocking can each be held against it.
import { createCipheriv, createHash } from "node:crypto";
import { writeFileSync } from "node:fs";

const CHUNK = 64;
const LABEL = "spywake shared clip\n";
const made = (name, length) => {
  const blocks = Array.from({ length: Math.ceil(length / 32) }, (_, i) => createHash("sha256").update(`${name} ${i}`).digest());
  return Buffer.concat(blocks).subarray(0, length);
};
// A plain one, so that no search for leaked secrets stops at it.
const key = Buffer.from(Array.from({ length: 32 }, (_, i) => i >> 2));
const clip = made("shared clip fixture: the clip", 16).toString("base64url");

/** One chunk: what it holds locked, with its tag behind it. */
function lock(number, chunk, last, plain) {
  const nonce = Buffer.alloc(12);
  nonce.writeUInt32BE(number, 0);
  nonce.writeBigUInt64BE(BigInt(chunk), 4);
  const cipher = createCipheriv("aes-256-gcm", key, nonce);
  cipher.setAAD(Buffer.concat([Buffer.from(LABEL), Buffer.from([last ? 1 : 0])]));
  return Buffer.concat([cipher.update(plain), cipher.final(), cipher.getAuthTag()]);
}

function file(name, number, about, plain) {
  const chunks = Math.ceil(plain.length / CHUNK);
  const locked = Array.from({ length: chunks }, (_, n) =>
    lock(number, n, n === chunks - 1, plain.subarray(n * CHUNK, (n + 1) * CHUNK)));
  return { name, number, about, chunks, plain: plain.toString("base64url"), locked: Buffer.concat(locked).toString("base64url") };
}

const play = made("play", 3 * CHUNK);
const original = made("original", CHUNK - 1);
const about = {
  v: 1, camera: "Café <b>door</b>", start_us: 1798722312000000, end_us: 1798722432000000, zone: "America/Chicago",
  play: { bytes: play.length, codec: "avc1.640028", width: 1920, height: 1080, duration_us: 120000000 },
  original: { bytes: original.length, codec: "hvc1.1.6.L153.B0", width: 3840, height: 2160, duration_us: 120000000 },
};

writeFileSync(new URL("shared-clip.json", import.meta.url), JSON.stringify({
  about: "A clip shared with a link, before and after it is locked: AES-256-GCM in chunks. Everything is made up, and shared-clip.mjs makes this file. Bytes are in base64url without padding. Real clips have chunks of 1048576 bytes; here they have chunk_bytes, and nothing else is different. nonce: the file's number in 4 bytes, then the chunk's in 8, big-endian. Additional data: label, then one byte, 1 for the file's last chunk and 0 for any other.",
  clip,
  key: key.toString("base64url"),
  chunk_bytes: CHUNK,
  label: LABEL,
  files: [
    file("about", 0, "JSON; its last chunk is shorter than the others", Buffer.from(JSON.stringify(about))),
    file("play", 1, "three whole chunks: the last one is as long as the others, and none follows it", play),
    file("original", 2, "one chunk, a byte short of a whole one", original),
  ],
}, null, 2) + "\n");
