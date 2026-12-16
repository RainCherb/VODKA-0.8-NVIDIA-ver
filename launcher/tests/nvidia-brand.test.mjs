import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'

const read = path => readFileSync(new URL('../' + path, import.meta.url), 'utf8')
const config = JSON.parse(read('src-tauri/tauri.conf.json'))
const edition = 'VODKA ' + config.version.split('.').slice(0, 2).join('.') + ' - NVIDIA ver.'

test('Windows edition keeps the launcher, caption and core identity aligned', () => {
  assert.equal(config.version, JSON.parse(read('package.json')).version)
  assert.equal(config.productName, edition)
  assert.equal(config.bundle.publisher, 'RainCherb')
  assert.equal(config.app.windows.find(w => w.label === 'main').title, edition)
  assert.ok(read('index.html').includes('<title>' + edition + '</title>'))
  assert.match(read('src/shell.ts'), /esc\(document\.title\)/)
  assert.ok(read('src/shell.ts').includes('aria-label="VODKA NVIDIA ver"'))
  assert.match(read('src/shell.ts'), /class="wordmark-by"[^>]*>NVIDIA ver<\/span>/)
  assert.doesNotMatch(read('src/shell.ts'), /Original: skuza|VODKA by skuza/)
  assert.ok(read('src-tauri/src/platform/windows/desktop.rs').includes(edition))
  assert.ok(read('../apps/larp/src/main.rs').includes(edition))
  assert.ok(read('../crates/larp-gpu/src/host.rs').includes('w!("' + edition + '")'))
  assert.equal(config.identifier, 'app.raincherb.vodka.nvidia')
})

test('portable launcher, runner and shortcut share the dedicated Windows shell identity', () => {
  const identity = read('../apps/windows_identity.rs')
  assert.ok(identity.includes('APP_ID: &str = "' + config.identifier + '"'))
  assert.match(identity, /SetCurrentProcessExplicitAppUserModelID\(id\.as_ptr\(\)\)/)
  const launcher = read('src-tauri/src/main.rs')
  assert.match(launcher, /windows_identity::set_app_id\(\);[\s\S]*tauri::Builder::default/)
  assert.match(read('../apps/larp/src/main.rs'), /windows_identity::set_app_id\(\);/)
  const link = read('src-tauri/src/platform/windows/shortcut.rs')
  assert.ok(link.includes('"VODKA - NVIDIA ver.lnk"'))
  assert.match(link, /SetValue\(&PKEY_AppUserModel_ID,[\s\S]*file\.Save/)
  assert.doesNotMatch(link, /"VODKA(?: \(quick play\))?\.lnk"/)
})

test('distinct release roles retain paired build stamps without relying on the updater', () => {
  for (const [file, role] of [['src-tauri/src/main.rs', 'launcher'], ['../apps/larp/src/main.rs', 'runner']]) {
    const source = read(file)
    assert.ok(source.includes('VODKA-CHANNEL:RainCherb/vodka-rtx;VODKA-ROLE:' + role + ';'))
    assert.match(source, /#\[used\]\s*static RELEASE_CHANNEL:/)
    assert.match(source, /std::hint::black_box\(RELEASE_CHANNEL\)/)
    assert.ok(source.includes('concat!("VODKA-BUILD-ID:", env!("VODKA_BUILD_ID"), ";")'))
  }
})

test('the displayed launcher version matches both locked Rust packages and the updater', () => {
  for (const [manifest, lock, name] of [
    ['../apps/larp/Cargo.toml', '../Cargo.lock', 'larp'],
    ['src-tauri/Cargo.toml', 'src-tauri/Cargo.lock', 'larp-launcher'],
  ]) {
    assert.equal(read(manifest).match(/^version = "([^"]+)"$/m)?.[1], config.version, manifest)
    const packages = read(lock).replaceAll('\r\n', '\n').split('[[package]]\n')
      .filter(pkg => pkg.startsWith('name = "' + name + '"\n'))
    assert.equal(packages.length, 1, lock)
    assert.equal(packages[0].match(/^version = "([^"]+)"$/m)?.[1], config.version, lock)
  }
  assert.ok(read('src-tauri/src/updater.rs').includes('pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");'))
  assert.match(read('src/updates.ts'), /const version = state\.boot\.appVersion\b/)
})
