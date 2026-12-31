// The page that opens copies of events with no server.
import { Decrypter } from 'age-encryption';
import { join, newest } from './parts.js';

const $ = (id) => document.getElementById(id);
const say = (text) => { $('said').textContent = text; };
const make = (tag, props = {}) => Object.assign(document.createElement(tag), props);
let run = 0;
let urls = [];
const urlOf = (blob) => {
  const url = URL.createObjectURL(blob);
  urls.push(url);
  return url;
};

const isOtherKey = (error) => /no identity matched/i.test(String(error));
const WHAT = [['full-', 'Watch'], ['small-', 'Watch the small video']];

function eventItem(folder, inside, details, picture, open) {
  const item = make('li');
  const words = make('div');
  words.append(make('b', { textContent: details.camera ? `${details.camera}${details.seen?.length ? `: ${details.seen.join(', ')}` : ''}` : folder }));
  if (details.began) {
    const zone = details.time_zone ? { timeZone: details.time_zone } : {};
    words.append(make('span', { textContent: new Date(details.began).toLocaleString([], { dateStyle: 'full', timeStyle: 'medium', ...zone }) }));
  }
  if (details.camera && !details.complete) words.append(make('span', { textContent: 'Only part of this event was kept.' }));
  const parts = (what) => inside.filter((file) => file.name.startsWith(what));
  const which = WHAT.filter(([what]) => parts(what).length);
  which.forEach(([what, label], i) => {
    const button = make('button', { type: 'button', textContent: which.length === 1 ? 'Watch' : label, className: i ? '' : 'main' });
    button.onclick = async () => {
      button.disabled = true;
      try {
        const videos = join(await Promise.all(parts(what).map(open)));
        const box = make('div', { className: 'play' });
        videos.forEach((video, n) => {
          const url = urlOf(video);
          const name = `${folder.split('/').at(-1) || 'event'}${n ? `-${n + 1}` : ''}.mp4`;
          const link = make('div');
          link.append(make('a', { href: url, download: name, textContent: 'Save the video' }));
          const player = make('video', { src: url, controls: true, autoplay: n === 0, muted: true, playsInline: true });
          player.onerror = () => player.replaceWith(make('p', { textContent: 'This browser can’t play this video. Save it, and open it with a video player or another browser.' }));
          box.append(player, link);
        });
        item.querySelector('.play')?.remove();
        item.append(box);
      } catch (error) {
        say(isOtherKey(error) ? 'This video, or part of it, was locked with another key.' : `A file of ${folder || 'this event'} is damaged or missing. Download the folder again.`);
      } finally {
        button.disabled = false;
      }
    };
    words.append(button);
  });
  if (!which.length) words.append(make('span', { textContent: 'No video was copied.' }));
  const img = make('img', { alt: '', hidden: !picture });
  if (picture) img.src = urlOf(new Blob([picture]));
  item.append(picture ? img : make('div'), words);
  return item;
}

async function show() {
  const mine = ++run;
  const chosen = [...$('folder').files, ...$('files').files];
  const files = chosen.filter((file) => file.name.endsWith('.age'));
  const key = $('key').value.replace(/\s/g, '').toUpperCase();
  urls.forEach((url) => URL.revokeObjectURL(url));
  urls = [];
  $('events').replaceChildren();
  if (!chosen.length) return say('');
  if (!files.length) return say('There are no copies in there. Choose the folder of a day, or of one event.');
  if (!key) return say('Now type or paste your key.');
  const lock = new Decrypter();
  try {
    lock.addIdentity(key);
  } catch {
    return say('This isn’t a whole key yet, or a letter in it is wrong. Check each group of letters.');
  }
  const open = async (file) => lock.decrypt(new Uint8Array(await file.arrayBuffer()));
  const events = Map.groupBy(files, (file) => (file.webkitRelativePath || '').split('/').slice(0, -1).join('/'));
  say('Opening…');
  let shown = 0;
  let damaged = 0;
  let other = 0;
  for (const [folder, inside] of [...events].sort(([a], [b]) => (a < b ? 1 : -1))) {
    // details-1 is from the start of the event, the last from its end; the same with the pictures.
    const last = (what) => {
      const name = newest(inside.map((file) => file.name), what);
      return inside.find((file) => file.name === name);
    };
    try {
      const [details, picture] = [last('details'), last('picture')];
      const said = details ? JSON.parse(new TextDecoder().decode(await open(details))) : {};
      const image = picture ? await open(picture) : null;
      if (mine !== run) return;
      $('events').append(eventItem(folder, inside, said, image, open));
      shown++;
    } catch (error) {
      if (mine !== run) return;
      if (isOtherKey(error)) other++;
      else damaged++;
    }
  }
  if (other && !shown && !damaged) return say('This key doesn’t open these copies. They were locked with another one.');
  const others = other ? ` ${other} ${other === 1 ? 'was' : 'were'} locked with another key.` : '';
  say(`${shown} event${shown === 1 ? '' : 's'}.${others}${damaged ? ` ${damaged} couldn’t be opened: files of ${damaged === 1 ? 'it are' : 'them are'} damaged.` : ''}`);
}
for (const id of ['folder', 'files']) $(id).onchange = show;
$('key').oninput = show;
document.querySelector('form').onsubmit = (event) => event.preventDefault();
