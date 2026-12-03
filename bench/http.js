// SPDX-License-Identifier: MIT
// Only four fixed query cases: no caller-provided path, target, draft or send payload.
import http from 'k6/http';
import { check, sleep } from 'k6';
import { Counter, Rate, Trend } from 'k6/metrics';

const base = __ENV.BASE_URL || 'http://127.0.0.1:18701';
if (!/^http:\/\/(127\.0\.0\.1|localhost):[0-9]+$/.test(base)) throw new Error('BASE_URL must be loopback http with an explicit port');
const kind = __ENV.CASE || 'current';
if (!['health', 'current', 'read_same', 'login_status'].includes(kind)) throw new Error('unsupported read-only CASE');
const mode = __ENV.MODE || 'steady';
if (!['steady', 'burst', 'arrival'].includes(mode)) throw new Error('MODE must be steady, burst or arrival');
const vus = Number(__ENV.CONCURRENCY || 1);
if (!Number.isInteger(vus) || vus < 1 || vus > 64) throw new Error('CONCURRENCY must be 1..64');
const run = __ENV.RUN_ID || 'manual';
const caseId = __ENV.CASE_ID || `${kind}-${mode}-${vus}`;
for (const id of [run, caseId]) if (!/^[a-zA-Z0-9._-]{1,64}$/.test(id)) throw new Error('invalid correlation ID');
const duration = __ENV.DURATION || '20s';
const timeout = __ENV.TIMEOUT || '120s';
const thinkMs = Number(__ENV.THINK_MS || 20);
if (!Number.isFinite(thinkMs) || thinkMs < 0 || thinkMs > 60000) throw new Error('invalid THINK_MS');
const rate = Number(__ENV.RATE || 1);
if (!Number.isInteger(rate) || rate < 1) throw new Error('RATE must be a positive integer');
const executor = mode === 'burst'
  ? { executor: 'per-vu-iterations', vus, iterations: 1, maxDuration: '5m' }
  : mode === 'arrival'
    ? { executor: 'constant-arrival-rate', rate, timeUnit: __ENV.TIME_UNIT || '1s', duration, preAllocatedVUs: vus, maxVUs: vus }
    : { executor: 'constant-vus', vus, duration };
export const options = {
  scenarios: { measured: { ...executor, gracefulStop: '150s' } },
  maxRedirects: 0,
  summaryTrendStats: ['avg', 'min', 'med', 'p(95)', 'p(99)', 'max'],
  thresholds: { unexpected_result: ['rate==0'], correlation_missing: ['rate==0'] },
};
const roundtrip = new Trend('client_roundtrip_ms', true);
const success = new Rate('business_success');
const unexpected = new Rate('unexpected_result');
const missing = new Rate('correlation_missing');
const busy = new Counter('ui_busy_responses');

export default function () {
  const clientId = `${__VU}-${__ITER}`;
  const params = { timeout, redirects: 0, headers: {
    'Content-Type': 'application/json', 'X-Bench-Run-Id': run,
    'X-Bench-Case-Id': caseId, 'X-Client-Request-Id': clientId,
  }, tags: { case: kind, mode } };
  const path = { health: '/health', current: '/v1/messages/current?limit=20',
    read_same: '/v1/messages/read', login_status: '/v1/wechat/login/status' }[kind];
  // Date.now has millisecond precision; k6 native timings retain finer resolution too.
  const started = Date.now();
  const r = kind === 'read_same'
    ? http.post(base + path, JSON.stringify({ target: { kind: 'file_transfer' }, limit: 20 }), params)
    : http.get(base + path, params);
  const elapsed = Date.now() - started;
  const checkStarted = Date.now();
  let body = {};
  try { const parsed = r.json(); if (parsed && typeof parsed === 'object') body = parsed; }
  catch (_) { /* A malformed or missing body fails below. */ }
  const code = body && body.error ? body.error.code : '';
  const rejected = r.status === 429 && code === 'ui_busy';
  const businessState = ['logged_in', 'unknown', 'login_required', 'waiting_for_scan',
    'waiting_for_confirmation', 'qr_expired'].includes(body.state) ? body.state : '';
  const ok = r.status === 200 && (kind === 'health'
    ? body.status === 'ok'
    : kind === 'login_status' ? body.state === 'logged_in'
      : ['文件传输助手', 'File Transfer'].includes(body.chat) && body.scope === 'visible'
        && Array.isArray(body.items) && body.items.every(i => !i.text_truncated));
  const rawId = r.headers['X-Request-Id'];
  const requestId = Array.isArray(rawId) ? rawId[0] : (rawId || '');
  const correlated = r.status > 0 && /^[a-zA-Z0-9._-]+$/.test(requestId);
  success.add(ok); unexpected.add(!ok && !rejected); missing.add(!correlated);
  if (rejected) busy.add(1);
  roundtrip.add(elapsed, { outcome: ok ? 'success' : rejected ? 'busy' : 'unexpected' });
  check(r, { 'result is correct or explicitly busy': () => ok || rejected });
  // Never print response bodies, chat names, message contents or raw transport errors.
  console.log(JSON.stringify({ event: 'client_result', run_id: run, case_id: caseId,
    client_request_id: clientId, request_id: requestId, case: kind, mode,
    http_status: r.status, error_code: code, transport_error_code: r.error_code || 0,
    business_state: businessState,
    observation_mode: body.observation ? body.observation.mode : '',
    structure_age_ms: body.observation ? body.observation.structure_age_ms : null,
    event_watch_healthy: body.observation ? body.observation.event_watch_healthy : null,
    geometry_watch_healthy: body.observation ? body.observation.geometry_watch_healthy : null,
    outcome: ok ? 'success' : rejected ? 'busy' : 'unexpected',
    client_started_unix_ms: started, client_completed_unix_ms: started + elapsed,
    client_roundtrip_ms: elapsed, client_check_ms: Date.now() - checkStarted,
    http_req_duration_ms: r.timings.duration, connecting_ms: r.timings.connecting,
    blocked_ms: r.timings.blocked }));
  // Explicit closed-model think time prevents rejected callers from spinning without a pause.
  // Arrival-rate pacing is controlled by k6; never sleep in that mode.
  if (mode === 'steady' && thinkMs) sleep(thinkMs / 1000);
}

export function handleSummary(data) {
  return __ENV.SUMMARY_PATH ? { [__ENV.SUMMARY_PATH]: JSON.stringify(data, null, 2) } : {};
}
