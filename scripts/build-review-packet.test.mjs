import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';

import {
  buildReviewPacket,
  extractDiffCoveredLines,
  parseContextSpec,
  parseReviewPacketArgs,
  renderDeduplicatedContext,
} from './build-review-packet.mjs';

test('parseReviewPacketArgs validates flags and rejects conflicting or invalid values', () => {
  const defaults = parseReviewPacketArgs([]);
  assert.equal(defaults.ok, true);
  assert.equal(defaults.maxBytes, 130_000);
  assert.equal(defaults.unified, 5);

  const valid = parseReviewPacketArgs([
    '--range', 'HEAD~1..HEAD',
    '--context=Cargo.toml:1-20',
    '--max-bytes=64000',
    '--unified=3',
    '--json',
  ]);
  assert.equal(valid.ok, true);
  assert.equal(valid.range, 'HEAD~1..HEAD');
  assert.equal(valid.maxBytes, 64000);
  assert.equal(valid.unified, 3);
  assert.equal(valid.contexts.length, 1);

  assert.equal(parseReviewPacketArgs(['--staged', '--range=HEAD~1..HEAD']).ok, false);
  assert.equal(parseReviewPacketArgs(['--max-bytes=500']).ok, false);
  assert.equal(parseReviewPacketArgs(['--context=badspec']).ok, false);
  assert.equal(parseReviewPacketArgs(['--unknown']).ok, false);
  assert.equal(parseContextSpec('a.rs:10-5').ok, false);
});

test('extractDiffCoveredLines and renderDeduplicatedContext omit lines already shown in diff', () => {
  const sampleDiff = [
    'diff --git a/src/demo.rs b/src/demo.rs',
    '--- a/src/demo.rs',
    '+++ b/src/demo.rs',
    '@@ -2,4 +2,5 @@ fn demo() {',
    ' line2',
    '-old3',
    '+new3',
    '+new4',
    ' line5',
  ].join('\n');

  const covered = extractDiffCoveredLines(sampleDiff);
  assert.deepEqual([...covered.get('src/demo.rs')].sort((a, b) => a - b), [2, 3, 4, 5]);

  const fileLines = ['line1', 'line2', 'new3', 'new4', 'line5', 'line6'];
  const slice = renderDeduplicatedContext(fileLines, 1, 6, covered.get('src/demo.rs'));
  assert.equal(slice.includedLines, 2);
  assert.equal(slice.skippedLines, 4);
  assert.match(slice.rendered, /1 \| line1/);
  assert.match(slice.rendered, /4 lines already shown in diff omitted/);
  assert.match(slice.rendered, /6 \| line6/);
});

test('buildReviewPacket produces a bounded deduplicated packet from repo git history', () => {
  const repoRoot = process.cwd();
  const packet = buildReviewPacket(repoRoot, {
    range: 'HEAD~1..HEAD',
    staged: false,
    maxBytes: 200_000,
    unified: 3,
    contexts: [{ filePath: 'Cargo.toml', start: 1, end: 10 }],
    includeLog: true,
    includeStat: true,
  });
  assert.ok(packet.bytes > 0);
  assert.equal(packet.withinBudget, true);
  assert.match(packet.content, /# Review Packet/);
  assert.match(packet.content, /## Unified Diff/);
  assert.match(packet.content, /### Cargo\.toml:1-10/);

  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-review-pkt-'));
  try {
    const outPath = path.join(tempDir, 'packet.md');
    fs.writeFileSync(outPath, packet.content, 'utf8');
    assert.equal(fs.statSync(outPath).size, packet.bytes);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});
