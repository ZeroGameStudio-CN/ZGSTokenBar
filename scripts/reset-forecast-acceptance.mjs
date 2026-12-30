import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import path from 'node:path';

const [cli, fixture] = process.argv.slice(2);
if (!cli || !fixture) throw new Error('Expected published CLI path and fixture root.');
fs.mkdirSync(fixture, { recursive: true });
const data = path.join(fixture, 'isolated-data');
const env = { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: data };
for (const key of ['COCKPIT_TOOLS_DATA_DIR', 'CODEX_HOME', 'ANTIGRAVITY_DATA_DIR', 'CLAUDE_CONFIG_DIR', 'GROK_HOME', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE']) {
  env[key] = path.join(fixture, 'sandbox', key);
  fs.mkdirSync(env[key], { recursive: true });
}

function invoke(args, expectedStatus = 0) {
  return new Promise((resolve, reject) => {
    const child = spawn(cli, [...args, '--json'], {
      env,
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    let stdout = '';
    let stderr = '';
    const timer = setTimeout(() => {
      child.kill();
      reject(new Error(`CLI timed out for args=${args.join(' ')}`));
    }, 15000);
    child.stdout.setEncoding('utf8');
    child.stderr.setEncoding('utf8');
    child.stdout.on('data', chunk => { stdout += chunk; });
    child.stderr.on('data', chunk => { stderr += chunk; });
    child.on('error', err => { clearTimeout(timer); reject(err); });
    child.on('close', status => {
      clearTimeout(timer);
      try {
        assert.equal(status, expectedStatus, `args=${args.join(' ')}\nstdout=${stdout}\nstderr=${stderr}`);
        assert.equal(stderr, '');
        const envelope = JSON.parse(stdout);
        assert.equal(envelope.schemaVersion, 1);
        assert.equal(envelope.ok, expectedStatus === 0);
        resolve(envelope);
      } catch (err) {
        reject(err);
      }
    });
  });
}

const nowIso = new Date().toISOString();
const futureIso = new Date(Date.now() + 8 * 3600 * 1000).toISOString();
const recentIso = new Date(Date.now() - 30 * 60 * 1000).toISOString();
const agedIso = new Date(Date.now() - 18 * 3600 * 1000).toISOString();

const mockPayload = {
  schemaVersion: 1,
  service: 'zgs-external-monitors',
  generatedAt: nowIso,
  staleAfterSeconds: 900,
  providers: {
    codex: {
      provider: 'codex',
      product: 'Codex',
      status: 'imminent',
      lastCheckedAt: nowIso,
      source: 'nextreset',
      healthStatus: 'ok',
      activeForecast: {
        eventId: '2137714741552595054',
        signal: 'imminent',
        announcedAt: recentIso,
        expectedAt: futureIso,
        summaryZh: '官方称明天将再次重置额度。',
        translationZh: '明天会再次重置。',
        originalText: 'We will reset again tomorrow',
        url: 'https://x.com/thsottiaux/status/2137714741552595054',
        author: 'thsottiaux',
        source: 'deepseek+reset-archive',
        via: 'NextReset',
      },
      latestReset: null,
      recentEvents: [],
    },
    antigravity: {
      provider: 'antigravity',
      product: 'AGY',
      status: 'rolling_out',
      lastCheckedAt: nowIso,
      source: 'nextreset',
      healthStatus: 'ok',
      activeForecast: null,
      latestReset: {
        eventId: '2137657618319728735',
        signal: 'rolling_out',
        announcedAt: agedIso,
        summaryZh: 'AGY 宣布重置 Gemini 额度。',
        originalText: 'Resetting Gemini quota again for all Antigravity users!',
        url: 'https://x.com/_mohansolo/status/2137657618319728735',
        author: '_mohansolo',
        source: 'structured-reset',
        via: 'NextReset',
        modelScope: ['Gemini'],
      },
      recentEvents: [],
    },
  },
};

let requests = 0;
const server = http.createServer((req, res) => {
  if (req.url === '/reset-forecast.json') {
    requests += 1;
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(mockPayload));
    return;
  }
  res.writeHead(404);
  res.end('not found');
});

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
const { port } = server.address();
const feedUrl = `http://127.0.0.1:${port}/reset-forecast.json`;

try {
  const rootHelp = await invoke(['help']);
  assert.ok(rootHelp.result.commands.some(line => line.startsWith('reset-forecast ')));

  const rfHelp = await invoke(['reset-forecast', 'help']);
  assert.ok(rfHelp.result.commands.some(line => line.includes('reset-forecast config')));

  const mods = await invoke(['--profile', 'headless', 'plugin', 'list']);
  const rfMod = mods.result.find(m => m.id === 'zgstokenbar.monitor.reset-forecast');
  assert.ok(rfMod, 'reset-forecast module missing from plugin list');
  assert.equal(rfMod.enabled, false, 'reset-forecast must default to disabled');

  // Default disabled status & refresh make zero network calls
  const initStatus = await invoke(['--profile', 'headless', 'reset-forecast', 'status']);
  assert.equal(initStatus.result.enabled, false);
  assert.equal(initStatus.result.snapshot.sourceKind, 'disabled');
  const disabledRefresh = await invoke(['--profile', 'headless', 'reset-forecast', 'refresh']);
  assert.equal(disabledRefresh.result.enabled, false);
  assert.equal(requests, 0);

  // Reject invalid remote plaintext HTTP URL
  const badUrl = await invoke(['--profile', 'headless', 'reset-forecast', 'config', '--url', 'http://example.com/feed.json'], 2);
  assert.equal(badUrl.error.code, 'invalid_arguments');

  // Configure custom loopback URL and enable
  const cfg = await invoke([
    '--profile', 'headless', 'reset-forecast', 'config',
    '--enable', '--mode', 'custom', '--url', feedUrl, '--poll-minutes', '3', '--alerts', 'on',
  ]);
  assert.equal(cfg.result.enabled, true);
  assert.equal(cfg.result.mode, 'custom');
  assert.equal(cfg.result.feedUrl, feedUrl);
  assert.equal(cfg.result.pollMinutes, 3);
  assert.equal(cfg.result.alerts, true);

  // Live refresh against isolated mock server
  const ref = await invoke(['--profile', 'headless', 'reset-forecast', 'refresh']);
  assert.equal(requests, 1);
  assert.equal(ref.result.snapshot.sourceKind, 'custom');
  assert.equal(ref.result.snapshot.stale, false);
  assert.equal(ref.result.snapshot.providers.codex.status, 'imminent');
  assert.equal(ref.result.snapshot.providers.codex.activeForecast.eventId, '2137714741552595054');
  assert.equal(ref.result.snapshot.providers.codex.activeForecast.expectedTimeExact, false);
  assert.equal(ref.result.snapshot.providers.antigravity.status, 'quiet');
  assert.equal(ref.result.snapshot.providers.antigravity.latestReset.signal, 'completed');
  assert.deepEqual(ref.result.snapshot.providers.antigravity.latestReset.modelScope, ['Gemini']);

  // Read back cached status without hitting network again
  const cached = await invoke(['--profile', 'headless', 'reset-forecast', 'status']);
  assert.equal(requests, 1);
  assert.equal(cached.result.snapshot.providers.codex.status, 'imminent');
  assert.ok(fs.existsSync(path.join(data, 'reset-forecast-cache.json')));

  // Local quota telemetry showing an early reset after `announcedAt` must clear the lingering imminent forecast
  const preResetIso = new Date(Date.now() - 10 * 60 * 1000).toISOString();
  const postResetIso = new Date(Date.now() - 5 * 60 * 1000).toISOString();
  const oldDeadlineIso = new Date(Date.now() + 5 * 86400 * 1000).toISOString();
  const newDeadlineIso = new Date(Date.now() + 7 * 86400 * 1000).toISOString();
  fs.writeFileSync(
    path.join(data, 'quota-rate-history.json'),
    JSON.stringify({
      version: 2,
      series: {
        'codex.demo1\u00007d': [
          { capturedAt: preResetIso, usedPercent: 100, resetsAt: oldDeadlineIso },
          { capturedAt: postResetIso, usedPercent: 0, resetsAt: newDeadlineIso },
        ],
      },
    }),
  );
  const reconciledStatus = await invoke(['--profile', 'headless', 'reset-forecast', 'status']);
  assert.equal(requests, 1);
  assert.equal(reconciledStatus.result.snapshot.providers.codex.status, 'completed');
  assert.equal(reconciledStatus.result.snapshot.providers.codex.activeForecast ?? null, null);
  assert.equal(reconciledStatus.result.snapshot.providers.codex.latestReset.source, 'local-quota-observed');

  const reconciledRefresh = await invoke(['--profile', 'headless', 'reset-forecast', 'refresh']);
  assert.equal(requests, 2);
  assert.equal(reconciledRefresh.result.snapshot.providers.codex.status, 'completed');
  assert.equal(reconciledRefresh.result.snapshot.providers.codex.activeForecast ?? null, null);

  // Clear URL and disable cleanly
  const off = await invoke(['--profile', 'headless', 'reset-forecast', 'config', '--disable', '--url', 'none']);
  assert.equal(off.result.enabled, false);
  assert.equal(off.result.feedUrl, '');

  console.log('PASS shipped CLI reset-forecast config, custom feed fetch, local reconciliation, cache, and validation');
} finally {
  server.close();
}
