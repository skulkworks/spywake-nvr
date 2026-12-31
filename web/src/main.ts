import './ui/tokens.css';
import './ui/base.css';
import { mount } from 'svelte';
import App from './App.svelte';
import { pageMedia } from './lib/sw/media-proxy';
import { fetchScreen, isLate } from './ui/late-screens';
import { currentRoute, rewriteLegacyAddress } from './ui/router';

rewriteLegacyAddress();
// The media worker's script comes while the session is read: the first picture waits for it.
if (location.protocol === 'https:') pageMedia(location.origin);
const { screen } = currentRoute();
// So do the files of Settings or Events. One that doesn't is fetched again, and said, by Frame.
if (isLate(screen)) fetchScreen(screen).catch(() => {});

mount(App, { target: document.getElementById('app')! });
