import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import { readPartialType } from './source-files.mjs';

const sampler = fs.readFileSync('src/ZGSTokenBar.App/SystemUsageSampler.cs', 'utf8');
const popover = readPartialType('src/ZGSTokenBar.App/SystemUsagePopoverForm.cs');
const application = readPartialType('src/ZGSTokenBar.App/QuotaApplicationContext.cs');
const project = fs.readFileSync('src/ZGSTokenBar.App/ZGSTokenBar.App.csproj', 'utf8');

test('system usage stays local, dependency-free, and avoids sensitive process metadata', () => {
  assert.doesNotMatch(sampler, /HttpClient|Process\.Start|powershell/i);
  assert.doesNotMatch(sampler, /CommandLine|MainModule|ExecutablePath|MainWindowTitle/i);
  assert.doesNotMatch(project, /PackageReference/);
});

test('GPU and process sampling avoid per-counter managed string allocations and working-set bloat', () => {
  assert.match(sampler, /Marshal\.ReAllocHGlobal/);
  assert.doesNotMatch(sampler, /Marshal\.PtrToStringUni/);
  assert.doesNotMatch(sampler, /new List<GpuCounterSample>/);
  assert.match(sampler, /process->WorkingSetPrivateSize/);
  assert.doesNotMatch(sampler, /\(ulong\)process->WorkingSetSize/);
  assert.match(popover, /snapshot\.TopProcesses\.Take\(5\)/);
  assert.doesNotMatch(application, /_bar\.SetSystemUsage\(_systemUsageSampler\.Sample\(\)\)/);
});
