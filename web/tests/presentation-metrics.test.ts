import { expect, it } from 'vitest';
import { matchPresentation, parseTrace, presentationWindow } from './e2e/presentation-metrics';

function trace() {
  const events: ReturnType<typeof parseTrace> = [];
  const worker = { pid: 1, tid: 2 };
  const viz = { pid: 3, tid: 4 };
  let sequence = 0;
  function mark(lane: number, draw: number, at: number, delayUs = 30_000) {
    events.push(
      { ...worker, name: `sw-draw-start:${lane}:${draw}`, ts: at },
      { ...worker, name: `sw-draw:${lane}:${draw}:${delayUs}`, ts: at + 100 },
    );
  }
  function submit(lane: number, at: number, mode: 'presented' | 'composed' | 'received' = 'presented', direct = false, feedbackUs = 500) {
    const id = ++sequence;
    const frame = { surface_frame_trace_id: id, frame_sink_id: { frame_sink_client_id: 5, frame_sink_id: 2 ** 31 + lane } };
    if (direct) {
      events.push({ ...worker, name: 'Graphics.Pipeline', ts: at,
        args: { chrome_graphics_pipeline: { ...frame, step: 'STEP_SUBMIT_COMPOSITOR_FRAME' } } });
    } else events.push({ ...worker, name: 'CanvasResourceDispatcher::DispatchFrame', ts: at });
    events.push({ ...viz, name: 'Graphics.Pipeline', ts: at + 100,
      args: { chrome_graphics_pipeline: { ...frame, step: 'STEP_RECEIVE_COMPOSITOR_FRAME' } } });
    if (mode === 'received') return;
    events.push(
      { ...viz, name: 'Graphics.Pipeline', ts: at + 200, args: { chrome_graphics_pipeline: {
        step: 'STEP_DRAW_AND_SWAP', display_trace_id: id,
      } } },
      { ...viz, name: 'Graphics.Pipeline', ts: at + 220, args: { chrome_graphics_pipeline: {
        step: 'STEP_SURFACE_AGGREGATION', display_trace_id: id, aggregated_surface_frame_trace_ids: [id],
      } } },
      { ...viz, name: 'Graphics.Pipeline.DrawAndSwap', ph: 'b', ts: at + 240, id2: { local: String(id) } },
      { ...viz, name: 'Graphics.Pipeline.DrawAndSwap', ph: 'e', ts: at + feedbackUs, id2: { local: String(id) } },
    );
    if (mode === 'presented') events.push({ ...viz, name: 'Display::FrameDisplayed', ts: at + feedbackUs });
  }
  return { events, mark, submit };
}

it('retains full-width compositor identifiers when reading Chrome traces', () => {
  const events = parseTrace('{"traceEvents":[{"args":{"chrome_graphics_pipeline":{"surface_frame_trace_id":-686988031516596501,"display_trace_id":32}}}]}');
  expect(events[0].args?.chrome_graphics_pipeline).toEqual({ surface_frame_trace_id: '-686988031516596501', display_trace_id: 32 });
});

it('matches submissions before or after paint completion to their own canvas and feedback', () => {
  const { events, mark, submit } = trace();
  for (let i = 1; i <= 4; i++) {
    mark(0, i, i * 10_000);
    submit(0, i * 10_000 + (i === 4 ? 50 : 150), 'presented', i === 4);
  }
  const result = matchPresentation(events);
  expect(result.draws).toEqual([
    ...[1, 2, 3].map((draw) => ({ lane: 0, draw, delay_us: 30_550, after_draw_us: 550, submitted_before_end: false })),
    { lane: 0, draw: 4, delay_us: 30_450, after_draw_us: 450, submitted_before_end: true },
  ]);
  expect(result.submissions.by_trace_id).toBe(1);
  expect(presentationWindow(result, 0, 0, 4)).toMatchObject({
    presentation_own_count: 4, presentation_own_ratio: 1, presentation_submitted_before_end: 1, presentation_unmatched: 0,
  });
});

it('distinguishes draws without distinct submissions from received, aggregated, and in-flight frames', () => {
  const { events, mark, submit } = trace();
  for (const lane of [0, 1]) for (let i = 1; i <= 3; i++) {
    const at = (i * 2 + lane) * 10_000;
    mark(lane, i, at);
    submit(lane, at + 150);
  }
  mark(0, 4, 100_000); // No dispatch before the next paint on the same tile.
  mark(1, 4, 101_000);
  submit(1, 101_150);
  mark(0, 5, 110_000);
  submit(0, 110_150, 'received');
  mark(0, 6, 120_000);
  submit(0, 120_150, 'composed');
  mark(0, 7, 130_000);
  submit(0, 130_150);
  mark(1, 5, 140_000);
  submit(1, 140_150, 'composed');
  const result = matchPresentation(events);
  expect(result.unmatched).toEqual([
    { lane: 0, draw: 4, reason: 'no_distinct_submission' },
    { lane: 0, draw: 5, reason: 'superseded' },
    { lane: 0, draw: 6, reason: 'aggregated_without_feedback' },
    { lane: 1, draw: 5, reason: 'in_flight' },
  ]);
  expect(presentationWindow(result, 0, 3, 7)).toMatchObject({
    presentation_own_count: 1, presentation_own_ratio: 0.25, presentation_delay_us: { samples: 1, p99: 30_550 },
    presentation_unmatched: 3,
    presentation_unmatched_reasons: { no_distinct_submission: 1, superseded: 1, aggregated_without_feedback: 1 },
  });
  expect(presentationWindow(result, 1, 3, 6).presentation_unmatched_reasons.missing_mark).toBe(1);
});

it('rejects a dispatch before the start mark, a wrong sink and two submissions even when one falls inside the paint', () => {
  const { events, mark, submit } = trace();
  for (const lane of [0, 1]) for (let draw = 1; draw <= 3; draw++) {
    const at = (2 * draw + lane) * 10_000;
    mark(lane, draw, at);
    submit(lane, at + 150);
  }
  submit(0, 100_000);
  mark(0, 4, 100_050);
  mark(0, 5, 120_000);
  submit(1, 120_150);
  mark(0, 6, 140_000);
  submit(0, 140_050);
  submit(0, 141_150);
  mark(0, 7, 160_000);
  submit(0, 160_150);
  const result = matchPresentation(events);
  expect(result.draws.filter(({ lane }) => lane === 0).map(({ draw }) => draw)).toEqual([1, 2, 7]);
  expect(result.unmatched).toEqual(expect.arrayContaining([
    { lane: 0, draw: 3, reason: 'unattributed' },
    { lane: 0, draw: 4, reason: 'no_distinct_submission' },
    { lane: 0, draw: 5, reason: 'no_distinct_submission' },
    { lane: 0, draw: 6, reason: 'unattributed' },
  ]));
});

it.each(['dispatch', 'receipt', 'feedback'])('rejects a frame with an unlinked %s or feedback predating its draw', (broken) => {
  const { events, mark, submit } = trace();
  for (let draw = 1; draw <= 3; draw++) {
    mark(0, draw, draw * 10_000);
    submit(0, draw * 10_000 + 150);
  }
  mark(0, 4, 40_000);
  submit(0, 40_150);
  const index = events.findIndex(({ name, ts, ph }) => ts >= 40_000 &&
    (broken === 'dispatch' ? name === 'CanvasResourceDispatcher::DispatchFrame' :
      broken === 'receipt' ? name === 'Graphics.Pipeline' : name === 'Graphics.Pipeline.DrawAndSwap' && ph === 'e'));
  if (broken === 'feedback') {
    events[index].ts = 39_999;
    events.find(({ name, ts }) => name === 'Display::FrameDisplayed' && ts > 40_000)!.ts = 39_999;
  } else events.splice(index, 1);
  const result = matchPresentation(events);
  expect(result.draws.map(({ draw }) => draw)).toEqual([1, 2, 3]);
  expect(result.unmatched[0]).toMatchObject({ lane: 0, draw: 4 });
});

it('keeps feedback delayed past one refresh out of the confirmed count when the next draw has no submission', () => {
  const { events, mark, submit } = trace();
  for (let draw = 1; draw <= 3; draw++) {
    mark(0, draw, draw * 10_000);
    submit(0, draw * 10_000 + 150);
  }
  mark(0, 4, 40_000);
  submit(0, 59_850);
  mark(0, 5, 60_000);
  mark(0, 6, 80_000);
  submit(0, 80_150);
  const result = matchPresentation(events, 16_667);
  expect(result.draws.map(({ draw }) => draw)).toEqual([1, 2, 3, 6]);
  expect(result.unmatched).toEqual([
    { lane: 0, draw: 5, reason: 'no_distinct_submission' },
    { lane: 0, draw: 4, reason: 'shared_or_shifted' },
  ]);
});


it.each([
  { start: 169, feedback: [55_730, 55_000], delays: [15_770, 16_000], terminal: 'no_distinct_submission' },
  { start: 259, feedback: [54_600, 55_050, 55_000], delays: [16_070, 16_010, 16_000], terminal: 'no_distinct_submission' },
  { start: 313, feedback: [55_500], delays: [15_530], terminal: 'in_flight' },
] as const)('reclassifies the entire tile-four chain starting at draw $start', ({ start, feedback, delays, terminal }) => {
  const { events, mark, submit } = trace();
  const lane = 3;
  const at = (draw: number) => draw * 50_000;
  for (let draw = start - 3; draw < start; draw++) {
    mark(lane, draw, at(draw));
    submit(lane, at(draw) + 150);
  }
  mark(lane, start, at(start));
  submit(lane, at(start) + 150);
  submit(lane, at(start) + 1_500);
  feedback.forEach((afterPaint, index) => {
    const draw = start + index + 1;
    mark(lane, draw, at(draw), delays[index]);
    submit(lane, at(draw) + 48_000, 'presented', false, afterPaint + 100 - 48_000);
  });
  const end = start + feedback.length + 1;
  mark(lane, end, at(end));
  if (terminal === 'no_distinct_submission') {
    mark(lane, end + 1, at(end + 1));
    submit(lane, at(end + 1) + 150);
  }
  const result = matchPresentation(events, 16_700);
  expect(result.draws.map(({ draw }) => draw).filter((draw) => start <= draw && draw <= end)).toEqual([]);
  const reasons = new Map(result.unmatched.map(({ draw, reason }) => [draw, reason]));
  expect(reasons.get(start)).toBe('unattributed');
  for (let draw = start + 1; draw < end; draw++) expect(reasons.get(draw)).toBe('shared_or_shifted');
  expect(reasons.get(end)).toBe(terminal);
});
