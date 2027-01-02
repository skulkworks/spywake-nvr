// Plays what examples/clip_sound.rs made and says how long after its white picture each tone is heard: in Chrome, in
// Playwright's WebKit, in Safari's engine, in Firefox and in macOS's own player. reference.mp4, by ffmpeg, shows what a player is off by
// itself. No sound leaves the computer.
//
//   node crates/sw-server/tests/clip_sound/play.mjs DIR [NAME...]     DIR has reference.mp4 and out/, NAME is part of a file's name
//
// It needs web/node_modules with Playwright's WebKit, Chrome, and swiftc.
import { execFile, execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { join } from "node:path";

const here = import.meta.dirname;
const { chromium, webkit } = createRequire(join(process.env.SW_WEB ?? join(here, "../../../../web"), "package.json"))("@playwright/test");
const [dir, ...names] = process.argv.slice(2);
const SECONDS = 7.8;
const files = readdirSync(join(dir, "out")).filter(name => name.endsWith(".mp4")).filter(name => !names.length || names.some(part => name.includes(part)));
// As Safari wants them spelled, which the others take too.
const codec = name => name.startsWith("aac") || name === "reference.mp4" ? "mp4a.40.2" : name.startsWith("opus") ? "Opus" : "fLaC";
const pictures = name => {
  const data = readFileSync(join(dir, name === "reference.mp4" ? "" : "out", name));
  return "avc1." + data.subarray(data.indexOf("avcC") + 5, data.indexOf("avcC") + 8).toString("hex").toUpperCase();
};
// A plain file of ffmpeg's can't be fed in pieces.
const all = [["reference.mp4", ""], ...files.flatMap(name => [[name, ""], [name, `video/mp4; codecs="${pictures(name)},${codec(name)}"`]])];

let posted;
const server = createServer((request, answer) => {
  if (request.method === "POST") {
    const parts = [];
    return request.on("data", part => parts.push(part)).on("end", () => { answer.end(); posted(JSON.parse(Buffer.concat(parts).toString())); });
  }
  const name = decodeURIComponent(request.url.slice(1));
  const file = !name ? join(here, "play.html") : name === "reference.mp4" ? join(dir, name) : join(dir, "out", name);
  if (!existsSync(file) || name.includes("/")) return answer.writeHead(404).end();
  const data = readFileSync(file), range = /bytes=(\d+)-(\d*)/.exec(request.headers.range ?? "");
  const [from, to] = range ? [Number(range[1]), range[2] ? Math.min(Number(range[2]), data.length - 1) : data.length - 1] : [0, data.length - 1];
  answer.writeHead(range ? 206 : 200, { "content-type": name ? "video/mp4" : "text/html", "accept-ranges": "bytes", ...(range && { "content-range": `bytes ${from}-${to}/${data.length}` }) });
  answer.end(data.subarray(from, to + 1));
});
await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
const site = `http://127.0.0.1:${server.address().port}/`;

async function browser(kind, options) {
  const open = await kind.launch(options), heard = {}, waiting = [...all];
  await Promise.all(Array.from({ length: 10 }, async () => {
    for (let next; (next = waiting.shift());) {
      const page = await open.newPage();
      await page.goto(site);
      await page.mouse.click(5, 5);
      heard[next.join("|")] = await page.evaluate(([file, type, seconds]) => check(file, type, seconds), [...next, SECONDS]);
      await page.close();
    }
  }));
  await open.close();
  return heard;
}
async function firefox() {
  const profile = mkdtempSync(join(dir, "firefox-"));
  writeFileSync(join(profile, "user.js"), 'user_pref("media.autoplay.default",0);user_pref("media.autoplay.blocking_policy",0);user_pref("datareporting.policy.dataSubmissionEnabled",false);user_pref("app.update.enabled",false);');
  const heard = new Promise(resolve => { posted = resolve; });
  const running = spawn("/Applications/Firefox.app/Contents/MacOS/firefox", ["--headless", "--no-remote", "--profile", profile, `${site}#${encodeURIComponent(JSON.stringify([SECONDS, all]))}`], { stdio: "ignore" });
  const found = await Promise.race([heard, new Promise((_, no) => setTimeout(no, 60_000, "nothing in a minute"))]).finally(() => running.kill());
  await new Promise(resolve => running.on("exit", resolve));
  rmSync(profile, { recursive: true, force: true });
  return found;
}
const program = join(dir, "player");
if (!existsSync(program) || statSync(program).mtimeMs < statSync(join(here, "player.swift")).mtimeMs) {
  execFileSync("swiftc", ["-O", join(here, "player.swift"), "-o", program], { stdio: "inherit" });
}
const run = args => new Promise((resolve, reject) => execFile(program, args, { timeout: 170_000, maxBuffer: 1e8 }, (error, out) => error ? reject(error) : resolve(JSON.parse(out))));
// PLAYERS names the ones to try, by a part of their name.
const wanted = name => !process.env.PLAYERS || process.env.PLAYERS.split(",").some(part => name.includes(part));
const paths = ["reference.mp4", ...files].map(name => [name + "|", join(dir, name === "reference.mp4" ? "" : "out", name)]);
const players = await Promise.all([
  ["Chrome", () => browser(chromium, { channel: "chrome", args: ["--autoplay-policy=no-user-gesture-required"] })],
  ["Playwright's WebKit", () => browser(webkit, {})],
  ["Safari's engine", () => run(["web", site, String(SECONDS), ...all.map(each => each.join("|"))])],
  ["Firefox", firefox],
  ["macOS player", () => run(["system", ...paths.map(([, path]) => path)]).then(heard => Object.fromEntries(paths.map(([name, path]) => [name, heard[path]])))],
].filter(([name]) => wanted(name)).map(async ([name, hear]) => [name, await hear().catch(error => ({ error: String(error) }))]));
// The pages and the program take it that the pictures turn white on each half second. Where they do, in seconds, by ffmpeg.
const white = Object.fromEntries(await Promise.all(paths.map(([name, path]) => new Promise((resolve, reject) => execFile("ffmpeg",
  ["-v", "error", "-threads", "1", "-i", path, "-an", "-vf", "scale=32:18,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-", "-f", "null", "-"], (error, out) => {
    if (error) return reject(error);
    const bright = [...out.matchAll(/pts_time:([\d.]+)\s+\S+YAVG=([\d.]+)/g)].map(([, at, light]) => [Number(at), light > 125]);
    resolve([name, bright.filter(([, now], n) => now && !bright[n - 1]?.[1]).map(([at]) => at)]);
  })))));
for (const [player, heard] of players) {
  console.log(`\n${player}` + (heard.error ? `: ${heard.error}` : ""));
  for (const key of all.map(each => each.join("|"))) {
    const found = heard[key];
    if (!found) continue;
    const late = (at, ms) => white[key.split("|")[0] + "|"].map(from => Math.round((at + 0.5 - from) * 1000 + ms)).sort((a, b) => Math.abs(a) - Math.abs(b))[0];
    const told = part => part ? `${part.at.map((at, i) => `${at}:${late(at, part.late[i])}`).join(" ")} (to ${part.reached} s)` : "-";
    const [name, type] = key.split("|");
    console.log(`  ${(name.replace(".mp4", "") + (type ? " fed" : "")).padEnd(20)} ${told(found.play)}  after a jump ${told(found.seek)}`
      + (found.loaded?.length > 1 ? `  IN PIECES ${JSON.stringify(found.loaded)}` : "") + (found.error ? `  ${found.error}` : ""));
  }
}
server.close();
