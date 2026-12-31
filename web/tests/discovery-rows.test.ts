// Add Cameras: what each found camera's row says, the order of the rows, and a row already added.
import { describe, expect, it } from 'vitest';
import type { AddedCamera, Candidate } from '../src/lib/sw/api';
import { addedText, addError, compareAddresses, deviceName, foundSummary, rowState, sortCandidates } from '../src/discovery-rows';

const candidate = (address: string, more: Partial<Candidate> = {}): Candidate => ({
  id: `id-${address}`, address, methods: ['onvif'], endpoints: { main: `rtsp://${address}/`, sub: null }, warnings: [], ...more,
});

describe('the row text', () => {
  it('names the device by make and model, either alone, or says neither was given', () => {
    expect(deviceName(candidate('192.0.2.1', { make: 'Lorex', model: 'LNB9242B' }))).toBe('Lorex LNB9242B');
    expect(deviceName(candidate('192.0.2.1', { model: 'LNB9242B' }))).toBe('LNB9242B');
    expect(deviceName(candidate('192.0.2.1', { make: 'Lorex', model: null }))).toBe('Lorex');
    expect(deviceName(candidate('192.0.2.1'))).toBe('Make and model not given');
    expect(deviceName(candidate('192.0.2.1', { make: '  ', model: ' ' }))).toBe('Make and model not given');
  });

  it('does not repeat a make the model already starts with', () => {
    expect(deviceName(candidate('192.0.2.1', { make: 'Lorex', model: 'Lorex LNB9242B' }))).toBe('Lorex LNB9242B');
  });

  it('says what it is added as, by name when the server gave one', () => {
    expect(addedText('Front door')).toBe('Added as Front door');
    expect(addedText(null)).toBe('Added');
  });

  it('counts what was found and how many are added', () => {
    expect(foundSummary(10, 9)).toBe('10 cameras found · 9 added');
    expect(foundSummary(1, 0)).toBe('1 camera found');
    expect(foundSummary(2, 2)).toBe('2 cameras found · all added');
  });
});

describe('the order of the rows', () => {
  it('sorts IPv4 addresses by number, not as text', () => {
    const sorted = sortCandidates([candidate('192.0.2.100'), candidate('192.0.2.9'), candidate('10.0.0.20'), candidate('192.0.2.10')]);
    expect(sorted.map(({ address }) => address)).toEqual(['10.0.0.20', '192.0.2.9', '192.0.2.10', '192.0.2.100']);
  });

  it('puts IPv4 first, then IPv6 by number, then host names by name', () => {
    const sorted = sortCandidates([
      candidate('camera10.example'), candidate('2001:db8::10'), candidate('camera9.example'), candidate('[2001:db8::9]'), candidate('192.0.2.1'),
    ]);
    expect(sorted.map(({ address }) => address)).toEqual(['192.0.2.1', '[2001:db8::9]', '2001:db8::10', 'camera9.example', 'camera10.example']);
  });

  it('sorts IPv4-mapped IPv6 addresses by their whole address, the dotted part as two groups', () => {
    const sorted = sortCandidates([candidate('::ffff:192.0.2.10', { id: 'a' }), candidate('::ffff:192.0.2.9', { id: 'b' }), candidate('[::ffff:10.0.0.1]', { id: 'c' })]);
    expect(sorted.map(({ address }) => address)).toEqual(['[::ffff:10.0.0.1]', '::ffff:192.0.2.9', '::ffff:192.0.2.10']);
    expect(compareAddresses('::ffff:192.0.2.9', '::ffff:192.0.2.10')).toBeLessThan(0);
    expect(compareAddresses('::ffff:c000:209', '::ffff:192.0.2.9')).toBe(0);
  });

  it('keeps the list given and breaks ties by candidate', () => {
    const list = [candidate('192.0.2.2', { id: 'b' }), candidate('192.0.2.2', { id: 'a' })];
    expect(sortCandidates(list).map(({ id }) => id)).toEqual(['a', 'b']);
    expect(list.map(({ id }) => id)).toEqual(['b', 'a']);
    expect(compareAddresses('192.0.2.2', '192.0.2.2')).toBe(0);
  });
});

describe('a row’s state', () => {
  const added = (camera_id: string): AddedCamera => ({ candidate_id: 'x', camera_id });

  it('is added, with the camera’s ID and name, when the server says the device is a camera already', () => {
    expect(rowState(candidate('192.0.2.1', { camera_id: 'cam-1', camera_name: 'Front door', camera_match: 'key' }), undefined))
      .toEqual({ kind: 'added', id: 'cam-1', name: 'Front door', match: 'key', error: null, port: null });
  });

  it('is a likely camera, which may still be added, when only an address matched', () => {
    expect(rowState(candidate('192.0.2.18', { camera_id: 'cam-1', camera_name: 'Shed', camera_match: 'address' }), undefined))
      .toEqual({ kind: 'added', id: 'cam-1', name: 'Shed', match: 'address', error: null, port: null });
  });

  it('is added after an add in this sheet, by the name the add answered, with no read of the job', () => {
    const answered: AddedCamera = { candidate_id: 'x', camera_id: 'cam-4', camera_name: 'Porch' };
    expect(rowState(candidate('192.0.2.1'), answered)).toEqual({ kind: 'added', id: 'cam-4', name: 'Porch', match: 'key', error: null, port: null });
  });

  it('is added after an add in this sheet, named once a read of the job names the camera', () => {
    expect(rowState(candidate('192.0.2.1'), added('cam-2'))).toEqual({ kind: 'added', id: 'cam-2', name: null, match: 'key', error: null, port: null });
    expect(rowState(candidate('192.0.2.1', { camera_id: 'cam-2', camera_name: 'Garage', camera_match: 'key' }), added('cam-2')))
      .toEqual({ kind: 'added', id: 'cam-2', name: 'Garage', match: 'key', error: null, port: null });
    // Added anyway beside an address match: the new camera is the device's own.
    expect(rowState(candidate('192.0.2.18', { camera_id: 'cam-1', camera_name: 'Shed', camera_match: 'address' }), added('cam-3')))
      .toEqual({ kind: 'added', id: 'cam-3', name: null, match: 'key', error: null, port: null });
  });

  it('keeps a failed add anyway’s error beside the address match, and asks for a port’s approval beside it', () => {
    const shed = candidate('192.0.2.18', { camera_id: 'cam-1', camera_name: 'Shed', camera_match: 'address' });
    const refused: AddedCamera = { candidate_id: 'x', error: { code: 'forbidden', message: 'Refused.' } };
    expect(rowState(shed, refused)).toEqual({ kind: 'added', id: 'cam-1', name: 'Shed', match: 'address', error: 'Refused.', port: null });
    const port: AddedCamera = { candidate_id: 'x', error: { code: 'unsupported_feature', message: 'port' }, rtsp_port: 8554 };
    // The address match stays, still counted as added, with the port's approval offered beside it.
    expect(rowState(shed, port)).toEqual({ kind: 'added', id: 'cam-1', name: 'Shed', match: 'address', error: null, port: 8554 });
  });

  it('asks for the port’s approval when the add said so, and keeps any other error on the row', () => {
    const port: AddedCamera = { candidate_id: 'x', error: { code: 'unsupported_feature', message: 'port' }, rtsp_port: 8554 };
    expect(rowState(candidate('192.0.2.1'), port)).toEqual({ kind: 'approve', port: 8554, login: false });
    const refused: AddedCamera = { candidate_id: 'x', error: { code: 'forbidden', message: 'The camera refused the login.' } };
    expect(rowState(candidate('192.0.2.1'), refused)).toEqual({ kind: 'add', error: 'The camera refused the login.', login: false });
    expect(rowState(candidate('192.0.2.1'), undefined)).toEqual({ kind: 'add', error: null, login: false });
  });
});

describe('a refused add’s words', () => {
  const error = (code: string, message: string, more: { reason?: string; field?: string } = {}) => ({ code, message, ...more });

  it('says no saved login fits, or the camera refused them, and offers to enter one', () => {
    const none: AddedCamera = { candidate_id: 'x', error: error('invalid_value', 'None of the server’s saved logins could be tried at this camera.', { reason: 'no_credential' }) };
    expect(rowState(candidate('192.0.2.1'), none)).toEqual({
      kind: 'add', login: true, error: 'None of the server’s saved logins could be tried at this camera. Enter its login to add it.',
    });
    const refused: AddedCamera = { candidate_id: 'x', error: error('forbidden', 'The camera refused the saved logins the server tried.', { reason: 'credential_refused' }) };
    expect(rowState(candidate('192.0.2.1'), refused)).toEqual({
      kind: 'add', login: true, error: 'The camera refused the saved logins the server tried. Enter its login to add it.',
    });
  });

  it('says a login entered on the row was refused, and offers to enter it again', () => {
    const refused: AddedCamera = { candidate_id: 'x', error: error('forbidden', 'The camera refused this login.', { reason: 'credential_refused' }) };
    expect(rowState(candidate('192.0.2.1'), refused, true)).toEqual({
      kind: 'add', login: true, error: 'The camera refused this login. Check the user name and password, then try again.',
    });
  });

  it('shows a refused save as the server’s sentence, never the bare code', () => {
    const saved = error('invalid_value', 'The server couldn’t save this camera: the main stream address has a query parameter the server doesn’t take.', { reason: 'stream_query', field: 'endpoints.main' });
    expect(addError(saved, false)).toBe(saved.message);
    // An answer that is only its code (from an older server) still reads as a sentence.
    expect(addError(error('invalid_value', 'invalid value'), false)).toBe('The server couldn’t add this camera (invalid value).');
    expect(addError(error('unavailable', 'unavailable'), false)).toBe('The server couldn’t add this camera (unavailable).');
  });

  it('says a camera that only takes Basic got no password, in words', () => {
    expect(addError(error('unsupported_feature', 'basic_only'), false)).toBe(
      'This camera only accepts a password sent in a form anyone on the network can read, so the server didn’t send it.');
    expect(addError(error('unsupported_feature', 'whatever the server said', { reason: 'basic_only' }), false)).toBe(
      'This camera only accepts a password sent in a form anyone on the network can read, so the server didn’t send it.');
  });

  it('keeps a port to approve, and whether it needs the login entered on the row, past a failed request', () => {
    const port: AddedCamera = { candidate_id: 'x', error: error('unsupported_feature', 'port'), rtsp_port: 8554 };
    expect(rowState(candidate('192.0.2.1'), port, true)).toEqual({ kind: 'approve', port: 8554, login: true });
    // A request that failed left no answer: the row still offers the approval it had, with or without the login.
    expect(rowState(candidate('192.0.2.1'), undefined, false, { port: 8554, login: true })).toEqual({ kind: 'approve', port: 8554, login: true });
    expect(rowState(candidate('192.0.2.1'), undefined, false, { port: 8554, login: false })).toEqual({ kind: 'approve', port: 8554, login: false });
    // An answer settles it.
    const refused: AddedCamera = { candidate_id: 'x', error: error('forbidden', 'The camera refused this login.', { reason: 'credential_refused' }) };
    expect(rowState(candidate('192.0.2.1'), refused, true, { port: 8554, login: true }).kind).toBe('add');
    // An add anyway beside an address match keeps its port the same way.
    const known = candidate('192.0.2.1', { camera_id: 'c1', camera_name: 'Shed', camera_match: 'address' });
    expect(rowState(known, undefined, false, { port: 8554, login: false })).toEqual({
      kind: 'added', id: 'c1', name: 'Shed', match: 'address', error: null, port: 8554,
    });
  });

  it('says the camera didn’t answer a login, with Add to try once more', () => {
    const lost = 'The camera didn’t answer after the server sent the login, so it isn’t known whether the camera accepted it. Adding again tries it once more.';
    const unknown: AddedCamera = { candidate_id: 'x', error: error('unavailable', lost, { reason: 'login_unknown' }) };
    expect(rowState(candidate('192.0.2.1'), unknown)).toEqual({ kind: 'add', login: false, error: lost });
    expect(addError(error('unavailable', lost, { reason: 'login_unknown' }), true)).toBe(lost);
  });

  it('says a login entered on the row couldn’t be tried, without asking for one again', () => {
    const untried = error('invalid_value', 'The server couldn’t try this login at this camera.', { reason: 'no_credential' });
    expect(addError(untried, true)).toBe('The server couldn’t try this login at this camera.');
  });
});
