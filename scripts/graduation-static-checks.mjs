import fs from 'node:fs';
import path from 'node:path';
import process from 'node:process';

function fail(message) {
  console.error(`brand graduation check failed: ${message}`);
  process.exitCode = 1;
}

function collectTextFiles(root) {
  if (!fs.existsSync(root)) return [];
  return fs.readdirSync(root, { withFileTypes: true }).flatMap(entry => {
    const target = path.join(root, entry.name);
    if (entry.isDirectory()) {
      if (['target', 'bin', 'obj', 'assets', 'node_modules'].includes(entry.name)) return [];
      return collectTextFiles(target);
    }
    return /\.(rs|toml|html|css|js|json|manifest|md|mjs|ps1|ya?ml)$/.test(entry.name) ? [target] : [];
  });
}

const cargoToml = fs.readFileSync('Cargo.toml', 'utf8');
const productVersion = cargoToml.match(/\[workspace\.package\][\s\S]*?^\s*version\s*=\s*"([^"]+)"/m)?.[1]?.trim();
if (!productVersion) fail('Cargo.toml must define [workspace.package] version');

const toolchain = fs.readFileSync('rust-toolchain.toml', 'utf8');
if (!/channel\s*=\s*"stable"/.test(toolchain)) {
  fail('rust-toolchain.toml must pin stable channel');
}

const packageConfig = JSON.parse(fs.readFileSync('package.json', 'utf8'));
const packageLock = JSON.parse(fs.readFileSync('package-lock.json', 'utf8'));
if (packageConfig.name !== 'zgstokenbar' || packageConfig.version !== productVersion) {
  fail(`package identity must be zgstokenbar v${productVersion}`);
}
if (packageLock.version !== productVersion || packageLock.packages?.['']?.version !== productVersion) {
  fail('package-lock version must match Cargo.toml');
}
if (packageConfig.dependencies || packageConfig.devDependencies || packageConfig.build) {
  fail('Electron/npm dependencies and packager configuration must stay removed');
}
for (const script of ['build', 'test', 'dist', 'verify']) {
  if (!packageConfig.scripts?.[script]) fail(`missing ${script} script`);
}
if (!/^pwsh\s+-NoProfile\b/.test(packageConfig.scripts.dist)) {
  fail('dist script must invoke PowerShell 7 through pwsh');
}
if (packageConfig.scripts['deploy:local'] && !/^pwsh\s+-NoProfile\b/.test(packageConfig.scripts['deploy:local'])) {
  fail('deploy:local script must invoke PowerShell 7 through pwsh');
}
for (const scriptPath of [
  'scripts/build-native-portable.ps1',
  'scripts/cleanup-task.ps1',
  'scripts/deploy-local.ps1',
]) {
  const source = fs.readFileSync(scriptPath, 'utf8');
  if (!/^#Requires -Version 7\.0\s/m.test(source)) {
    fail(`${scriptPath} must require PowerShell 7`);
  }
}

const requiredPaths = [
  'Cargo.toml',
  'Cargo.lock',
  'rust-toolchain.toml',
  'crates/zgs-core/Cargo.toml',
  'crates/zgs-cli/Cargo.toml',
  'crates/zgs-app/Cargo.toml',
  'assets/THIRD_PARTY_NOTICES.md',
  'assets/app.manifest',
];
for (const requiredPath of requiredPaths) {
  if (!fs.existsSync(requiredPath)) fail(`missing ${requiredPath}`);
}

for (const retiredPath of [
  'native',
  'src',
  'tests',
  'tools',
  'Directory.Build.props',
  'global.json',
  'tsconfig.json',
  'tsconfig.renderer.json',
  'EULA.txt',
  'EULA.ko.txt',
]) {
  if (fs.existsSync(retiredPath)) fail(`retired legacy path still exists: ${retiredPath}`);
}

const appManifest = fs.readFileSync('crates/zgs-app/Cargo.toml', 'utf8');
if (!/name\s*=\s*"ZGSTokenBar"/.test(appManifest)) {
  fail('crates/zgs-app/Cargo.toml must build the ZGSTokenBar binary');
}
const cliManifest = fs.readFileSync('crates/zgs-cli/Cargo.toml', 'utf8');
if (!/name\s*=\s*"zgs-cli"/.test(cliManifest)) {
  fail('crates/zgs-cli/Cargo.toml must build the zgs-cli binary');
}

const noticesSource = fs.readFileSync('assets/THIRD_PARTY_NOTICES.md', 'utf8');
const appSourceBundle = collectTextFiles('crates/zgs-app/src')
  .map(file => fs.readFileSync(file, 'utf8'))
  .join('\n');
if (fs.existsSync('assets/icons')) {
  for (const entry of fs.readdirSync('assets/icons', { withFileTypes: true })) {
    if (!entry.isFile()) continue;
    if (!appSourceBundle.includes(`assets/icons/${entry.name}`)) {
      fail(`unused icon asset not referenced in crates/zgs-app/src: assets/icons/${entry.name}`);
    }
    if (!noticesSource.includes(entry.name)) {
      fail(`icon asset missing attribution in assets/THIRD_PARTY_NOTICES.md: assets/icons/${entry.name}`);
    }
  }
}

const activeFiles = [
  ...collectTextFiles('crates'),
  ...collectTextFiles('scripts'),
  ...collectTextFiles('docs'),
  ...collectTextFiles('.github'),
  'assets/THIRD_PARTY_NOTICES.md',
  'assets/app.manifest',
  'Cargo.toml',
  'rust-toolchain.toml',
  'package.json',
  '.gitignore',
  '.gitleaks.toml',
  'AGENTS.md',
  'README.md',
  'README.zh-CN.md',
  'SECURITY.md',
  'CONTRIBUTING.md',
  'CODE_OF_CONDUCT.md',
].filter(fs.existsSync);

const forbiddenText = [
  ['Where', 'MyTokens'].join(''),
  ['tail', '.', 'zerogamestudio', '.', 'com'].join(''),
  ['zgs', '-', 'worker'].join(''),
  ['personal', '-', 'codex', '-', 'skills'].join(''),
  ['C:\\', 'Users\\', '2025'].join(''),
  ['100.', '64.', '0.', '14'].join(''),
];
const forbiddenPatterns = [
  new RegExp(['c:', '(?:\\/|\\\\+)', 'users', '(?:\\/|\\\\+)', '2025'].join(''), 'i'),
];
for (const file of activeFiles) {
  const source = fs.readFileSync(file, 'utf8');
  for (const forbidden of forbiddenText) {
    if (source.toLowerCase().includes(forbidden.toLowerCase())) {
      fail(`public source contains private or legacy text in ${file}`);
    }
  }
  for (const pattern of forbiddenPatterns) {
    if (pattern.test(source)) {
      fail(`public source contains private path pattern in ${file}`);
    }
  }
}

if (process.exitCode) process.exit(process.exitCode);
console.log('brand graduation static checks passed');
