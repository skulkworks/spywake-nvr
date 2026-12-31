import { distribution } from './grid-metrics';

type Pipeline = { step?: string; display_trace_id?: unknown; surface_frame_trace_id?: unknown;
  aggregated_surface_frame_trace_ids?: unknown[]; frame_sink_id?: { frame_sink_client_id: number; frame_sink_id: number } };
type Event = { name: string; ph?: string; ts: number; pid: number; tid: number; id2?: { local?: string };
  args?: { data?: { callTime?: number }; chrome_graphics_pipeline?: Pipeline } };
type Timed<T> = { at: number; value: T };

export function parseTrace(source: string): Event[] {
  const trace = JSON.parse(source, (_key, value, context?: { source?: string }) =>
    typeof value === 'number' && !Number.isSafeInteger(value) && /^-?\d+$/.test(context?.source ?? '') ? context!.source : value);
  return trace.traceEvents ?? [];
}

// Pair ordered records only within a complete group. Losing one event must not
// shift the correspondence for the rest of the measurement.
function pair<T, U>(left: Timed<T>[], right: Timed<U>[], gap: number) {
  const ordered = [
    ...left.map(({ at, value }) => ({ at, left: value })),
    ...right.map(({ at, value }) => ({ at, right: value })),
  ].sort((a, b) => a.at - b.at);
  const pairs: [T, U][] = [];
  let a: Timed<T>[] = [];
  let b: Timed<U>[] = [];
  let last = -Infinity;
  for (const item of ordered) {
    if (item.at - last > gap) { a = []; b = []; }
    last = item.at;
    if ('left' in item) a.push({ at: item.at, value: item.left });
    else if (a.length) b.push({ at: item.at, value: item.right });
    if (a.length === b.length) {
      for (let index = 0; index < a.length; index++) {
        const elapsed = b[index].at - a[index].at;
        if (elapsed >= 0 && elapsed <= gap) pairs.push([a[index].value, b[index].value]);
      }
      a = [];
      b = [];
    }
  }
  return pairs;
}

const pipe = (event: Event) => event.args?.chrome_graphics_pipeline;
const thread = (event: Event) => `${event.pid}:${event.tid}`;
const byTime = (left: Event, right: Event) => left.ts - right.ts;
const sink = ({ frame_sink_id: id }: Pipeline) => id ? `${id.frame_sink_client_id}:${id.frame_sink_id}` : '';

export function matchPresentation(events: Event[], refreshIntervalUs = 1_000_000 / 60) {
  const starts = new Map<string, Event>();
  const timelines = new Map<string, Event[]>();
  for (const event of events.filter((event) => event.name.startsWith('sw-draw-start:')).sort(byTime)) {
    const match = /^sw-draw-start:(\d+):(\d+)$/.exec(event.name);
    if (!match) continue;
    const key = `${thread(event)}:${match[1]}`;
    starts.set(`${key}:${match[2]}`, event);
    const timeline = timelines.get(key) ?? [];
    timeline.push(event);
    timelines.set(key, timeline);
  }
  const nextStart = new Map([...timelines.values()].flatMap((timeline) =>
    timeline.slice(1).map((event, index) => [timeline[index], event.ts] as const)));
  const marks = events.flatMap((event) => {
    const match = /^sw-draw:(\d+):(\d+):(-?\d+)$/.exec(event.name);
    if (!match) return [];
    const start = starts.get(`${thread(event)}:${match[1]}:${match[2]}`);
    return [{ event, start, next: start ? nextStart.get(start) : undefined,
      lane: Number(match[1]), draw: Number(match[2]), delayUs: Number(match[3]) }];
  });
  const workers = new Set([...starts.values()].map(thread));
  const dispatch = events.filter((event) => event.name === 'CanvasResourceDispatcher::DispatchFrame' && workers.has(thread(event)));
  const pipelines = events.filter((event) => event.name === 'Graphics.Pipeline' && !!pipe(event));
  const receives = pipelines.filter((event) => pipe(event)?.step === 'STEP_RECEIVE_COMPOSITOR_FRAME' &&
    (pipe(event)?.frame_sink_id?.frame_sink_id ?? 0) >= 2 ** 31).sort(byTime);
  const sends = new Map<unknown, Event>(pipelines.filter((event) => pipe(event)?.step === 'STEP_SUBMIT_COMPOSITOR_FRAME' && workers.has(thread(event)))
    .flatMap((event) => {
      const id = pipe(event)?.surface_frame_trace_id;
      return id === undefined ? [] : [[id, event] as const];
    }));
  const dispatches = new Map(pair(dispatch.map((event) => ({ at: event.ts, value: event })),
    receives.map((event) => ({ at: event.ts, value: event })), 1_000));
  const sentForReceipt = new Map([...dispatches].map(([sent, receipt]) => [receipt, sent]));
  const submissions = receives.flatMap((receipt) => {
    const direct = sends.get(pipe(receipt)?.surface_frame_trace_id);
    const sent = direct ?? sentForReceipt.get(receipt);
    return sent ? [{ sent, receipt, id: sink(pipe(receipt)!), direct: !!direct }] : [];
  });
  const unmatchedDispatch = dispatch.filter((event) => !dispatches.has(event));
  const unlinkedReceipts = receives.filter((receipt) => !sentForReceipt.has(receipt) && !sends.has(pipe(receipt)?.surface_frame_trace_id));

  // Learn the exclusive sink for each tile from dispatches within a paint or
  // from short, complete batches that preserve the worker's dispatch order.
  const votes = new Map<number, Map<string, number>>();
  const ordinal = new Map([...workers].flatMap((worker) => pair(
    marks.filter((mark) => mark.start && thread(mark.event) === worker).map((mark) => ({ at: mark.start!.ts, value: mark })),
    submissions.filter(({ sent }) => thread(sent) === worker).map((submission) => ({ at: submission.sent.ts, value: submission })), 2_500))
    .map(([mark, submission]) => [submission, mark]));
  for (const submission of submissions) {
    const { sent, id } = submission;
    const mark = marks.find(({ start, event }) => start && thread(start) === thread(sent) && start.ts <= sent.ts && sent.ts <= event.ts) ??
      ordinal.get(submission);
    if (!mark) continue;
    const lane = votes.get(mark.lane) ?? new Map();
    votes.set(mark.lane, lane);
    lane.set(id, (lane.get(id) ?? 0) + 1);
  }
  const sinks = new Map<number, string>();
  for (const [lane, counts] of votes) {
    const ordered = [...counts].sort((a, b) => b[1] - a[1]);
    if (ordered[0][1] >= 3 && ordered[0][1] > (ordered[1]?.[1] ?? 0) * 2) sinks.set(lane, ordered[0][0]);
  }

  const feedback = new Set(events.filter((event) => event.name === 'Display::FrameDisplayed')
    .map((event) => `${thread(event)}:${event.ts}`));
  const swapEvents = events.filter((event) => event.name === 'Graphics.Pipeline.DrawAndSwap' && event.id2?.local).sort(byTime);
  const swaps = new Map<string, Event>();
  const presentations: { start: Event; at: number }[] = [];
  for (const event of swapEvents) {
    const key = `${thread(event)}:${event.id2!.local}`;
    if (event.ph === 'b') swaps.set(key, event);
    else if (event.ph === 'e') {
      const start = swaps.get(key);
      swaps.delete(key);
      if (start && feedback.has(`${thread(event)}:${event.ts}`)) presentations.push({ start, at: event.ts });
    }
  }
  const aggregate = pipelines.filter((event) => pipe(event)?.step === 'STEP_SURFACE_AGGREGATION').sort(byTime);
  const aggregations = new Map<unknown, number[]>();
  for (const event of aggregate) {
    for (const id of new Set(pipe(event)?.aggregated_surface_frame_trace_ids ?? [])) {
      const times = aggregations.get(id) ?? [];
      times.push(event.ts);
      aggregations.set(id, times);
    }
  }
  const display = pipelines.filter((event) => pipe(event)?.step === 'STEP_DRAW_AND_SWAP').sort(byTime);
  const included = new Map<unknown, { at: number; displayed: number }[]>();
  for (const frame of presentations) {
    const draw = display.findLast((event) => thread(event) === thread(frame.start) && event.ts <= frame.start.ts);
    if (!draw) continue;
    const composed = aggregate.find((event) => thread(event) === thread(draw) && event.ts >= draw.ts &&
      event.ts <= frame.start.ts && pipe(event)?.display_trace_id === pipe(draw)?.display_trace_id);
    if (!composed) continue;
    for (const id of new Set(pipe(composed)?.aggregated_surface_frame_trace_ids ?? [])) {
      const list = included.get(id) ?? [];
      list.push({ at: composed.ts, displayed: frame.at });
      included.set(id, list);
    }
  }
  const replaced = new Map<Event, number>();
  const latest = new Map<string, Event>();
  for (const receive of receives) {
    const id = sink(pipe(receive)!);
    const before = latest.get(id);
    if (before) replaced.set(before, receive.ts);
    latest.set(id, receive);
  }

  const presented = new Map<Event, number>();
  const aggregated = new Map<Event, number>();
  for (const receipt of receives) {
    const frameId = pipe(receipt)?.surface_frame_trace_id;
    const successor = replaced.get(receipt) ?? Infinity;
    const belongs = (at: number) => at >= receipt.ts && at < successor;
    const composed = aggregations.get(frameId)?.find(belongs);
    if (composed !== undefined) aggregated.set(receipt, composed);
    const displayed = included.get(frameId)?.find((entry) => belongs(entry.at));
    if (displayed) presented.set(receipt, displayed.displayed);
  }

  const draws: { lane: number; draw: number; delay_us: number; after_draw_us: number; submitted_before_end: boolean }[] = [];
  const unmatched: { lane: number; draw: number; reason: Unmatched }[] = [];
  const lastFeedback = Math.max(-Infinity, ...presentations.map(({ at }) => at));
  const sinkOwners = [...sinks.values()];
  for (const { lane, draw, start, next, event, delayUs } of marks) {
    const id = sinks.get(lane);
    if (!start || !id || sinkOwners.indexOf(id) !== sinkOwners.lastIndexOf(id)) {
      unmatched.push({ lane, draw, reason: 'unattributed' });
      continue;
    }
    const inInterval = (at: number) => at >= start.ts && at < (next ?? Infinity);
    const sameWorker = (candidate: Event) => thread(candidate) === thread(start);
    const candidates = submissions.filter((entry) => entry.id === id && sameWorker(entry.sent) && inInterval(entry.sent.ts));
    const uncertain = candidates.length > 1 || unmatchedDispatch.some((sent) => sameWorker(sent) && inInterval(sent.ts)) ||
      unlinkedReceipts.some((receipt) => sink(pipe(receipt)!) === id && inInterval(receipt.ts));
    if (uncertain || !candidates.length) {
      unmatched.push({ lane, draw, reason: uncertain ? 'unattributed' : next ? 'no_distinct_submission' : 'in_flight' });
      continue;
    }
    const { receipt, sent } = candidates[0];
    const at = presented.get(receipt);
    if (at !== undefined && at >= start.ts) {
      draws.push({ lane, draw, delay_us: delayUs + at - event.ts, after_draw_us: at - event.ts, submitted_before_end: sent.ts < event.ts });
    } else {
      const successor = replaced.get(receipt);
      const composed = aggregated.get(receipt);
      const reason = composed === undefined && successor !== undefined ? 'superseded' :
        successor === undefined && (composed ?? receipt.ts) >= lastFeedback ? 'in_flight' :
        composed !== undefined ? 'aggregated_without_feedback' : 'unattributed';
      unmatched.push({ lane, draw, reason });
    }
  }
  const shifted = new Set(unmatched.filter(({ reason }) =>
    reason === 'no_distinct_submission' || reason === 'in_flight' || reason === 'shared_or_shifted')
    .map(({ lane, draw }) => `${lane}:${draw}`));
  // Visit later draws first so an uncertain submission can propagate back along its tile.
  for (const { lane, draw, after_draw_us } of [...draws].sort((a, b) => b.draw - a.draw)) {
    if (after_draw_us <= refreshIntervalUs || !shifted.has(`${lane}:${draw + 1}`)) continue;
    shifted.add(`${lane}:${draw}`);
    unmatched.push({ lane, draw, reason: 'shared_or_shifted' });
  }
  const confirmed = draws.filter(({ lane, draw }) => !shifted.has(`${lane}:${draw}`));
  return { marks: marks.length, feedback: presentations.length, draws: confirmed, unmatched, refresh_interval_us: refreshIntervalUs,
    submissions: { linked: submissions.length, by_trace_id: submissions.filter(({ direct }) => direct).length,
      unlinked_dispatches: unmatchedDispatch.length, unlinked_receipts: unlinkedReceipts.length } };
}

type Unmatched = 'shared_or_shifted' | 'superseded' | 'in_flight' | 'no_distinct_submission' | 'aggregated_without_feedback' | 'unattributed';

export function presentationWindow(trace: ReturnType<typeof matchPresentation> | null | undefined, lane: number, start: number, end: number, scheduled?: ReadonlySet<number>) {
  const inWindow = (entry: { lane: number; draw: number }) => entry.lane === lane && entry.draw > start && entry.draw <= end && (!scheduled || scheduled.has(entry.draw));
  const matched = trace?.draws.filter(inWindow) ?? [];
  const unmatched = trace?.unmatched.filter(inWindow) ?? [];
  const total = scheduled?.size ?? end - start;
  const missing = total - matched.length - unmatched.length;
  const reasons: Record<Unmatched | 'missing_mark', number> = {
    shared_or_shifted: 0, superseded: 0, in_flight: 0, no_distinct_submission: 0, aggregated_without_feedback: 0, unattributed: 0, missing_mark: missing,
  };
  for (const draw of unmatched) reasons[draw.reason]++;
  return {
    presentation_delay_us: distribution(matched.map(({ delay_us }) => delay_us)),
    draw_end_to_presentation_us: distribution(matched.map(({ after_draw_us }) => after_draw_us)),
    presentation_own_count: matched.length,
    presentation_own_ratio: total ? matched.length / total : null,
    presentation_submitted_before_end: matched.filter(({ submitted_before_end }) => submitted_before_end).length,
    presentation_unmatched: total - matched.length,
    presentation_unmatched_reasons: reasons,
  };
}
