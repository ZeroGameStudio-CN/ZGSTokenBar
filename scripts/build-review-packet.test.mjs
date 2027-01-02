import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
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
  resolveRangeContextRev,
  unquoteGitPath,
} from './build-review-packet.mjs';

test('parseReviewPacketArgs validates flags and rejects conflicting, leading-dash, or flag-consuming values', () => {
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

  // Flag-consuming and leading-dash guards
  assert.equal(parseReviewPacketArgs(['--range', '--json']).ok, false);
  assert.equal(parseReviewPacketArgs(['--range', '-U99']).ok, false);
  assert.equal(parseReviewPacketArgs(['--range=-U99']).ok, false);
  assert.equal(parseReviewPacketArgs(['--range=--output=evil']).ok, false);
  assert.equal(parseReviewPacketArgs(['--out', '--json']).ok, false);
  assert.equal(parseReviewPacketArgs(['--out=--json']).ok, false);
  assert.equal(parseReviewPacketArgs(['--context', '--json']).ok, false);
});

test('unquoteGitPath and extractDiffCoveredLines handle git-quoted UTF-8, spaces, and escapes', () => {
  assert.equal(unquoteGitPath('"b/docs/\\344\\270\\255\\346\\226\\207.md"'), 'b/docs/中文.md');
  assert.equal(unquoteGitPath('"b/dir/file \\"q\\"\\\\x.txt"'), 'b/dir/file "q"\\x.txt');
  assert.equal(unquoteGitPath('b/plain/file.rs'), 'b/plain/file.rs');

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
    'diff --git "a/docs/\\344\\270\\255\\346\\226\\207.md" "b/docs/\\344\\270\\255\\346\\226\\207.md"',
    '--- "a/docs/\\344\\270\\255\\346\\226\\207.md"',
    '+++ "b/docs/\\344\\270\\255\\346\\226\\207.md"',
    '@@ -1,2 +1,2 @@',
    '-旧',
    '+新',
    ' 保留',
  ].join('\n');

  const covered = extractDiffCoveredLines(sampleDiff);
  assert.deepEqual([...covered.get('src/demo.rs')].sort((a, b) => a - b), [2, 3, 4, 5]);
  assert.deepEqual([...covered.get('docs/中文.md')].sort((a, b) => a - b), [1, 2]);

  const fileLines = ['line1', 'line2', 'new3', 'new4', 'line5', 'line6'];
  const slice = renderDeduplicatedContext(fileLines, 1, 6, covered.get('src/demo.rs'));
  assert.equal(slice.includedLines, 2);
  assert.equal(slice.skippedLines, 4);
  assert.match(slice.rendered, /1 \| line1/);
  assert.match(slice.rendered, /4 lines already shown in diff omitted/);
  assert.match(slice.rendered, /6 \| line6/);
});

test('resolveRangeContextRev distinguishes historical range endpoints from working-tree diffs', () => {
  assert.equal(resolveRangeContextRev(null), null);
  assert.equal(resolveRangeContextRev('HEAD~1'), null);
  assert.equal(resolveRangeContextRev('HEAD~2..HEAD~1'), 'HEAD~1');
  assert.equal(resolveRangeContextRev('origin/main...HEAD'), 'HEAD');
  assert.equal(resolveRangeContextRev('HEAD~1..'), 'HEAD');
  assert.equal(resolveRangeContextRev('origin/main...'), 'HEAD');
});

test('buildReviewPacket reads historical --context slices from git show instead of dirty working tree', () => {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'ztb-review-pkt-'));
  try {
    const repo = path.join(tempDir, 'repo');
    fs.mkdirSync(repo, { recursive: true });
    const env = {
      ...process.env,
      GIT_CONFIG_GLOBAL: path.join(tempDir, 'gitconfig'),
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_TERMINAL_PROMPT: '0',
    };
    const git = (...args) => {
      const res = spawnSync('git', args, { cwd: repo, env, encoding: 'utf8', windowsHide: true });
      assert.ifError(res.error);
      assert.equal(res.status, 0, res.stderr || res.stdout);
    };
    git('init', '-b', 'main');
    git('config', 'user.name', 'Packet Fixture');
    git('config', 'user.email', 'packet@example.test');
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'v1-1\nv1-2\nv1-3\nv1-4\nv1-5\nv1-6\n', 'utf8');
    git('add', 'demo.txt');
    git('commit', '-m', 'commit 1');
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'v1-1\nv1-2\nv2-changed3\nv1-4\nv1-5\nv2-tail6\n', 'utf8');
    git('add', 'demo.txt');
    git('commit', '-m', 'commit 2');
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'v3-1\nv3-2\nv3-3\nv3-4\nv3-5\nv3-tail6\n', 'utf8');
    git('add', 'demo.txt');
    git('commit', '-m', 'commit 3');
    // Also mutate working tree so working tree != HEAD != HEAD~1.
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'dirty-1\ndirty-2\ndirty-3\ndirty-4\ndirty-5\ndirty-6\n', 'utf8');

    const packet = buildReviewPacket(repo, {
      range: 'HEAD~2..HEAD~1',
      staged: false,
      maxBytes: 200_000,
      unified: 1,
      contexts: [{ filePath: 'demo.txt', start: 1, end: 6 }],
      includeLog: true,
      includeStat: true,
    });
    assert.ok(packet.bytes > 0);
    assert.equal(packet.withinBudget, true);
    assert.match(packet.content, /# Review Packet/);
    assert.match(packet.content, /## Unified Diff/);
    assert.match(packet.content, /### demo\.txt:1-6/);
    assert.match(packet.content, /already shown in diff omitted/);
    assert.match(packet.content, /1 \| v1-1/);
    assert.doesNotMatch(packet.content, /v3-1|dirty-1/);

    // Staged mode reads from index (:demo.txt), ignoring later unstaged working-tree edits.
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'staged-1\nv3-2\nv3-3\nv3-4\nv3-5\nstaged-tail6\n', 'utf8');
    git('add', 'demo.txt');
    fs.writeFileSync(path.join(repo, 'demo.txt'), 'unstaged-1\nunstaged-2\nunstaged-3\nunstaged-4\nunstaged-5\nunstaged-6\n', 'utf8');
    const stagedPkt = buildReviewPacket(repo, {
      range: null,
      staged: true,
      maxBytes: 200_000,
      unified: 1,
      contexts: [{ filePath: 'demo.txt', start: 1, end: 6 }],
      includeLog: false,
      includeStat: true,
    });
    assert.match(stagedPkt.content, /3 \| v3-3/);
    assert.doesNotMatch(stagedPkt.content, /unstaged-/);
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
});
