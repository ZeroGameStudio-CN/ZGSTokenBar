import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath } from 'node:url';

const DEFAULT_MAX_BYTES = 130_000;
const DEFAULT_UNIFIED = 5;

export function parseReviewPacketArgs(argv = process.argv.slice(2)) {
  const opts = {
    range: null,
    staged: false,
    out: null,
    maxBytes: DEFAULT_MAX_BYTES,
    unified: DEFAULT_UNIFIED,
    contexts: [],
    json: false,
    includeStat: true,
    includeLog: true,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--staged') {
      opts.staged = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--no-log') {
      opts.includeLog = false;
    } else if (arg === '--range' || arg.startsWith('--range=')) {
      const value = arg === '--range'
        ? (argv[i + 1] && !argv[i + 1].startsWith('-') ? argv[++i] : '')
        : arg.slice('--range='.length);
      const trimmed = (value || '').trim();
      if (!trimmed || trimmed.startsWith('-')) {
        return { ok: false, exitCode: 2, error: '--range requires a non-empty git revision range that does not start with "-".' };
      }
      opts.range = trimmed;
    } else if (arg === '--out' || arg.startsWith('--out=')) {
      const value = arg === '--out'
        ? (argv[i + 1] && !argv[i + 1].startsWith('-') ? argv[++i] : '')
        : arg.slice('--out='.length);
      const trimmed = (value || '').trim();
      if (!trimmed || trimmed.startsWith('--')) {
        return { ok: false, exitCode: 2, error: '--out requires an output file path.' };
      }
      opts.out = trimmed;
    } else if (arg === '--max-bytes' || arg.startsWith('--max-bytes=')) {
      const raw = arg === '--max-bytes' ? argv[++i] : arg.slice('--max-bytes='.length);
      const parsed = Number(raw);
      if (!Number.isInteger(parsed) || parsed < 1024) {
        return { ok: false, exitCode: 2, error: '--max-bytes must be an integer >= 1024.' };
      }
      opts.maxBytes = parsed;
    } else if (arg === '--unified' || arg.startsWith('--unified=')) {
      const raw = arg === '--unified' ? argv[++i] : arg.slice('--unified='.length);
      const parsed = Number(raw);
      if (!Number.isInteger(parsed) || parsed < 0 || parsed > 50) {
        return { ok: false, exitCode: 2, error: '--unified must be an integer between 0 and 50.' };
      }
      opts.unified = parsed;
    } else if (arg === '--context' || arg.startsWith('--context=')) {
      const value = arg === '--context'
        ? (argv[i + 1] && !argv[i + 1].startsWith('-') ? argv[++i] : '')
        : arg.slice('--context='.length);
      const spec = parseContextSpec(value);
      if (!spec.ok) return { ok: false, exitCode: 2, error: spec.error };
      opts.contexts.push(spec);
    } else {
      return { ok: false, exitCode: 2, error: `Unknown argument: ${arg}` };
    }
  }

  if (opts.staged && opts.range) {
    return { ok: false, exitCode: 2, error: '--staged cannot be combined with --range.' };
  }
  return { ok: true, ...opts };
}

export function parseContextSpec(raw) {
  if (!raw || typeof raw !== 'string') {
    return { ok: false, error: '--context requires <path>:<start>-<end>.' };
  }
  const match = raw.match(/^(.*):(\d+)-(\d+)$/);
  if (!match) {
    return { ok: false, error: `Invalid --context spec "${raw}". Expected <path>:<start>-<end>.` };
  }
  const filePath = match[1].trim();
  const start = Number(match[2]);
  const end = Number(match[3]);
  if (!filePath || !Number.isInteger(start) || !Number.isInteger(end) || start < 1 || end < start) {
    return { ok: false, error: `Invalid line range in --context spec "${raw}".` };
  }
  return { ok: true, filePath: filePath.replaceAll('\\', '/'), start, end };
}

export function unquoteGitPath(raw) {
  if (!raw || typeof raw !== 'string') return '';
  if (!raw.startsWith('"') || !raw.endsWith('"') || raw.length < 2) {
    return raw;
  }
  const inner = raw.slice(1, -1);
  const bytes = [];
  for (let i = 0; i < inner.length; i++) {
    const ch = inner[i];
    if (ch !== '\\' || i + 1 >= inner.length) {
      bytes.push(...Buffer.from(ch, 'utf8'));
      continue;
    }
    const next = inner[i + 1];
    if (next >= '0' && next <= '7' && i + 3 < inner.length
      && inner[i + 2] >= '0' && inner[i + 2] <= '7'
      && inner[i + 3] >= '0' && inner[i + 3] <= '7') {
      bytes.push(parseInt(inner.slice(i + 1, i + 4), 8));
      i += 3;
      continue;
    }
    const escMap = {
      a: 0x07,
      b: 0x08,
      t: 0x09,
      n: 0x0a,
      v: 0x0b,
      f: 0x0c,
      r: 0x0d,
      '"': 0x22,
      '\\': 0x5c,
    };
    if (Object.hasOwn(escMap, next)) {
      bytes.push(escMap[next]);
    } else {
      bytes.push(...Buffer.from(next, 'utf8'));
    }
    i += 1;
  }
  return Buffer.from(bytes).toString('utf8');
}

export function resolveRangeContextRev(range) {
  if (!range || typeof range !== 'string') return null;
  const trimmed = range.trim();
  if (!trimmed) return null;
  const threeDot = trimmed.indexOf('...');
  if (threeDot !== -1) {
    const endRev = trimmed.slice(threeDot + 3).trim();
    return endRev || 'HEAD';
  }
  const twoDot = trimmed.indexOf('..');
  if (twoDot !== -1) {
    const endRev = trimmed.slice(twoDot + 2).trim();
    return endRev || 'HEAD';
  }
  return null;
}

export function extractDiffCoveredLines(diffText) {
  const covered = new Map();
  let currentFile = null;
  let newLine = 0;

  for (const line of diffText.split(/\r?\n/)) {
    if (line.startsWith('+++ ')) {
      const rawTarget = line.slice('+++ '.length);
      if (rawTarget === '/dev/null') {
        currentFile = null;
        continue;
      }
      const unquoted = unquoteGitPath(rawTarget);
      if (unquoted.startsWith('b/')) {
        currentFile = unquoted.slice('b/'.length).replaceAll('\\', '/');
        if (!covered.has(currentFile)) covered.set(currentFile, new Set());
      } else {
        currentFile = null;
      }
      continue;
    }
    const hunk = line.match(/^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@/);
    if (hunk && currentFile) {
      newLine = Number(hunk[1]);
      continue;
    }
    if (!currentFile || newLine <= 0) continue;
    if (line.startsWith('+') || line.startsWith(' ')) {
      covered.get(currentFile).add(newLine);
      newLine += 1;
    }
  }
  return covered;
}

export function renderDeduplicatedContext(fileLines, start, end, coveredSet = new Set()) {
  const clampedStart = Math.max(1, start);
  const clampedEnd = Math.min(fileLines.length, end);
  const out = [];
  let skipped = 0;
  let omittedRun = 0;

  const flushOmitted = () => {
    if (omittedRun > 0) {
      out.push(`... (${omittedRun} line${omittedRun === 1 ? '' : 's'} already shown in diff omitted) ...`);
      omittedRun = 0;
    }
  };

  for (let lineNo = clampedStart; lineNo <= clampedEnd; lineNo++) {
    if (coveredSet.has(lineNo)) {
      skipped += 1;
      omittedRun += 1;
      continue;
    }
    flushOmitted();
    out.push(`${String(lineNo).padStart(5, ' ')} | ${fileLines[lineNo - 1]}`);
  }
  flushOmitted();

  return {
    rendered: out.join('\n'),
    includedLines: Math.max(0, clampedEnd - clampedStart + 1 - skipped),
    skippedLines: skipped,
  };
}

function runGit(repoRoot, args) {
  const proc = spawnSync('git', args, {
    cwd: repoRoot,
    encoding: 'utf8',
    windowsHide: true,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (proc.error) throw proc.error;
  if (proc.status !== 0) {
    throw new Error(`git ${args.join(' ')} failed (${proc.status}): ${(proc.stderr || '').trim()}`);
  }
  return proc.stdout;
}

export function buildReviewPacket(repoRoot, options) {
  if (options.range && String(options.range).trim().startsWith('-')) {
    throw new Error('--range must not start with "-".');
  }
  const diffBaseArgs = [`--unified=${options.unified}`, '--no-color'];
  const diffArgs = options.staged
    ? ['diff', '--cached', ...diffBaseArgs]
    : options.range
      ? ['diff', ...diffBaseArgs, options.range]
      : ['diff', ...diffBaseArgs];
  const statArgs = options.staged
    ? ['diff', '--cached', '--stat', '--no-color']
    : options.range
      ? ['diff', '--stat', '--no-color', options.range]
      : ['diff', '--stat', '--no-color'];

  const sections = [];
  sections.push('# Review Packet');
  sections.push('');
  sections.push(`- Target: ${options.staged ? 'staged index' : (options.range || 'working tree')}`);

  if (options.includeLog && options.range) {
    const logText = runGit(repoRoot, ['log', '--oneline', '--no-decorate', options.range]).trim();
    if (logText) {
      sections.push('');
      sections.push('## Commits');
      sections.push('```text');
      sections.push(logText);
      sections.push('```');
    }
  }

  const statText = runGit(repoRoot, statArgs).trim();
  if (statText) {
    sections.push('');
    sections.push('## Diff Stat');
    sections.push('```text');
    sections.push(statText);
    sections.push('```');
  }

  const diffText = runGit(repoRoot, diffArgs);
  const coveredMap = extractDiffCoveredLines(diffText);
  sections.push('');
  sections.push('## Unified Diff');
  sections.push('```diff');
  sections.push(diffText.trimEnd());
  sections.push('```');

  const sliceSummaries = [];
  if (options.contexts.length > 0) {
    const contextRev = options.staged ? '' : resolveRangeContextRev(options.range);
    sections.push('');
    sections.push('## Deduplicated Surrounding Context');
    for (const spec of options.contexts) {
      const absPath = path.resolve(repoRoot, spec.filePath);
      const relNorm = path.relative(repoRoot, absPath).replaceAll('\\', '/');
      if (relNorm.startsWith('..') || path.isAbsolute(relNorm)) {
        throw new Error(`Context path escapes repository root: ${spec.filePath}`);
      }
      const raw = contextRev !== null
        ? runGit(repoRoot, ['show', `${contextRev}:${relNorm}`])
        : fs.readFileSync(absPath, 'utf8');
      const lines = raw.split(/\r?\n/);
      const covered = coveredMap.get(relNorm) ?? new Set();
      const slice = renderDeduplicatedContext(lines, spec.start, spec.end, covered);
      sliceSummaries.push({
        file: relNorm,
        start: spec.start,
        end: spec.end,
        includedLines: slice.includedLines,
        skippedLines: slice.skippedLines,
      });
      sections.push('');
      sections.push(`### ${relNorm}:${spec.start}-${spec.end} (included=${slice.includedLines}, omitted_in_diff=${slice.skippedLines})`);
      sections.push('```text');
      sections.push(slice.rendered);
      sections.push('```');
    }
  }

  const content = `${sections.join('\n')}\n`;
  const bytes = Buffer.byteLength(content, 'utf8');
  return {
    content,
    bytes,
    maxBytes: options.maxBytes,
    withinBudget: bytes <= options.maxBytes,
    filesInDiff: [...coveredMap.keys()].sort(),
    contextSlices: sliceSummaries,
  };
}

function main() {
  const parsed = parseReviewPacketArgs(process.argv.slice(2));
  if (!parsed.ok) {
    console.error(parsed.error);
    process.exit(parsed.exitCode);
  }
  const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const packet = buildReviewPacket(repoRoot, parsed);

  if (parsed.out) {
    const outPath = path.resolve(parsed.out);
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, packet.content, 'utf8');
  } else if (!parsed.json) {
    process.stdout.write(packet.content);
  }

  const summary = {
    ok: packet.withinBudget,
    bytes: packet.bytes,
    maxBytes: packet.maxBytes,
    withinBudget: packet.withinBudget,
    filesInDiff: packet.filesInDiff,
    contextSlices: packet.contextSlices,
    out: parsed.out ? path.resolve(parsed.out) : null,
  };
  if (parsed.json) {
    console.log(JSON.stringify(summary, null, 2));
  } else if (parsed.out) {
    console.log(`Review packet written to ${summary.out} (${packet.bytes} bytes / max ${packet.maxBytes} bytes)`);
  }

  if (!packet.withinBudget) {
    console.error(`Review packet size (${packet.bytes} bytes) exceeds budget (${packet.maxBytes} bytes). Narrow --context or --unified.`);
    process.exit(3);
  }
}

const isMain = process.argv[1]
  && path.resolve(fileURLToPath(import.meta.url)).toLowerCase() === path.resolve(process.argv[1]).toLowerCase();
if (isMain) {
  main();
}
