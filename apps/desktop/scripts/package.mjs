// `pnpm package`: builds the installers for the system it runs on and puts them in downloads/ at the top of the repo.
// Each system's app can only be built on that system; .github/workflows/release.yml runs this on all three.
import { execSync } from 'node:child_process';
import { copyFileSync, mkdirSync, readdirSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const app = fileURLToPath(new URL('..', import.meta.url)), root = resolve(app, '../..'), out = join(root, 'downloads');
const { version } = JSON.parse(readFileSync(join(app, 'src-tauri/tauri.conf.json'), 'utf8'));
const run = (cmd, stdio = 'inherit') => execSync(cmd, { cwd: app, stdio, env: { APPIMAGE_EXTRACT_AND_RUN: '1', ...process.env } });

const mac = 'universal-apple-darwin'; // one app for Apple Silicon and Intel
const system = {
  win32: { args: '--bundles nsis', files: { nsis: ['.exe', 'windows.exe'] } },
  darwin: { args: `--target ${mac} --bundles dmg`, files: { dmg: ['.dmg', 'mac.dmg'] } },
  linux: { args: '--bundles deb,rpm,appimage', files: { deb: ['.deb', 'linux.deb'], rpm: ['.rpm', 'linux.rpm'], appimage: ['.AppImage', 'linux.AppImage'] } },
}[process.platform];
if (!system) throw new Error(`RemoteDesk has no app for ${process.platform}`);

const { GITHUB_REF_TYPE: type, GITHUB_REF_NAME: tag } = process.env;
if (type === 'tag' && tag !== `v${version}`) throw new Error(`the tag is ${tag}, but tauri.conf.json says version ${version}`);

try { run('nasm -v', 'ignore'); } catch { console.warn('\nWARNING: NASM not found. The app will work, but encode video about 4x slower (README: build requirements).\n'); }
if (process.platform === 'darwin') run('rustup target add aarch64-apple-darwin x86_64-apple-darwin');
run(`pnpm tauri build ${system.args}`);

const bundles = join(resolve(root, process.env.CARGO_TARGET_DIR ?? 'target'), process.platform === 'darwin' ? mac : '', 'release/bundle');
mkdirSync(out, { recursive: true });
for (const [dir, [ext, name]] of Object.entries(system.files)) {
  const made = readdirSync(join(bundles, dir)).filter(f => f.endsWith(ext) && f.includes(version));
  if (made.length !== 1) throw new Error(`expected one ${ext} of ${version} in ${join(bundles, dir)}, found ${made.length}`);
  copyFileSync(join(bundles, dir, made[0]), join(out, `RemoteDesk-${version}-${name}`));
  console.log(`downloads/RemoteDesk-${version}-${name}`);
}
