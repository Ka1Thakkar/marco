import { readFileSync, writeFileSync, readdirSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { workspaceVersion } from './release-plan.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const [command, tag] = process.argv.slice(2);
if (!['stamp', 'verify'].includes(command) || !/^v(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-beta\.[1-9]\d*)?$/.test(tag ?? '')) {
  throw new Error('Usage: release-version.mjs stamp|verify vX.Y.Z[-beta.N]');
}
const version = tag.slice(1);
const read = (path) => readFileSync(resolve(root, path), 'utf8').replace(/\r\n/g, '\n');
const write = (path, value) => writeFileSync(resolve(root, path), value);
const manifests = readdirSync(resolve(root, 'crates')).map((name) => read(`crates/${name}/Cargo.toml`));
const names = manifests.map((manifest) => {
  if (!/^version\.workspace\s*=\s*true$/m.test(manifest)) throw new Error('Crate does not inherit the workspace version');
  return manifest.match(/^name\s*=\s*"([^"]+)"/m)[1];
});
let cargo = read('Cargo.toml');
let lock = read('Cargo.lock');
const config = JSON.parse(read('crates/marco-app/tauri.conf.json'));
if (command === 'stamp') {
  cargo = cargo.replace(/(\[workspace\.package\][^]*?^version\s*=\s*)"[^"]+"/m, `$1"${version}"`);
  lock = lock.replace(/\[\[package\]\][^]*?(?=\[\[package\]\]|$)/g, (entry) => {
    const name = entry.match(/^name = "([^"]+)"/m)?.[1];
    return names.includes(name) ? entry.replace(/^version = "[^"]+"/m, `version = "${version}"`) : entry;
  });
  config.version = version;
  write('Cargo.toml', cargo);
  write('Cargo.lock', lock);
  write('crates/marco-app/tauri.conf.json', `${JSON.stringify(config, null, 2)}\n`);
}
if (workspaceVersion(cargo) !== version || config.version !== version) throw new Error('Tag, Cargo workspace and Tauri versions disagree');
for (const name of names) {
  const entry = lock.split('[[package]]').find((entry) => entry.includes(`\nname = "${name}"\n`));
  if (entry?.match(/^version = "([^"]+)"/m)?.[1] !== version) throw new Error(`Lockfile version differs for ${name}`);
}
console.log(`Verified ${tag}: workspace, Tauri and ${names.length} locked crates`);
