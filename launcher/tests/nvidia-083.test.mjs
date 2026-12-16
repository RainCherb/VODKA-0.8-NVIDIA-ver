// Cross-check the VODKA NVIDIA upgrade using the actual launcher handlers.
// Only IPC is simulated; these tests never download, install or load DLLs.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import { Script, createContext } from 'node:vm'
import ts from 'typescript'
import * as plan from '../src/runtimePlan.ts'
import { friendlyDescriptions, hdrSliderFields, segmentedTitleControls, titleSwitchOff } from '../src/controls.ts'
import { launcherScript, statements } from './launcher-source.mjs'

const read = file => readFileSync(new URL('../../' + file, import.meta.url), 'utf8').replaceAll('\r\n', '\n')
const late = 'dlss-latewarp'
const names = [
  'settingValue', 'getFieldDimState', 'saveTitleSetting', 'formatChoiceLabel', 'isNvidiaGpu', 'isBusyProcess',
  'selectedRuntimes', 'runRuntimeAction', 'installRuntimeIds', 'refreshRuntimes',
]
const handlers = statements.filter(node =>
  (ts.isFunctionDeclaration(node) && names.includes(node.name?.text)) ||
  (ts.isVariableStatement(node) && node.declarationList.declarations[0].name.getText() === 'TITLE_CASE'))
assert.equal(handlers.length, names.length + 1)
const script = new Script(launcherScript(handlers.map(node => node.getText()).join('\n')))

function session(gpu = 'NVIDIA GeForce RTX 3060', settings = {}) {
  const app = {
    ...plan, friendlyDescriptions, hdrSliderFields, titleSwitchOff, segmentedTitleControls, t: String,
    config: { launch: { dlssInt8: 'off', useMfgUnlocker: false }, paths: { larpExe: 'C:/VODKA NVIDIA/vodka.exe' } },
    boot: { platform: { agility: true, runnerChoices: [] } }, hardware: { vendorId: 0x10de, gpu }, hardwarePending: false,
    values: { reflex: 'boost', upscaler: 'dlss', frame_generation: 'off', frame_generator: 'default', ...settings },
    definitions: new Map(), pendingSettingWrites: {}, settingsRequest: 0, writes: [], actions: [], errors: [],
    tab: 'System', runtimeRequest: 0, runtimesChecked: true, updateChrome() {}, renderPane() {}, drawRuntimeProgress() {},
    packages: ['sdl', 'agility', 'dlss', 'streamline', 'mfg', late].map(id =>
      ({ id, status: id === late || id === 'mfg' ? 'Missing' : 'Verified' })),
    flushSettingWrites() {
      app.writes.push({ ...app.pendingSettingWrites })
      app.pendingSettingWrites = {}
    },
    setNotice(message, error) { if (error) app.errors.push(String(message)) },
    async invoke(command, { id, larpExe }) {
      app.actions.push([command, id, larpExe])
      if (command === 'runtime_status') return app.packages
      if (app.failure) throw app.failure
      return app.packages.map(pkg => pkg.id === id ? { ...pkg, status: 'Verified' } : pkg)
    },
  }
  script.runInContext(createContext(app))
  return app
}

test('Frame Warp opt-in recommends only its missing runtime; the recommendation does not install it', async () => {
  for (const [gpu, fg] of [['RTX 2060 SUPER', 'off'], ['GeForce RTX 3060', 'off'],
    ['GeForce RTX 4060 Laptop GPU', '2x'], ['NVIDIA GeForce RTX 5060', '4x']]) {
    const app = session(gpu, { frame_generation: fg })
    const before = { ...app.values }
    const pending = () => app.selectedRuntimes().pending.map(pkg => pkg.id)
    assert.deepEqual(pending(), [], gpu)
    assert.equal(app.getFieldDimState('frame_warp').disabled, false, gpu)
    assert.equal(app.getFieldDimState('frame_warp_reach').disabled, true, gpu)
    app.saveTitleSetting('frame_warp', 'on')
    assert.equal(app.getFieldDimState('frame_warp_reach').disabled, false, gpu)
    assert.deepEqual(app.writes, [{ frame_warp: 'on' }])
    assert.deepEqual(app.values, { ...before, frame_warp: 'on' })
    assert.deepEqual(pending(), [late], gpu)
    assert.deepEqual(app.actions, [])
    app.process = { active: true }
    await app.runRuntimeAction('all')
    assert.deepEqual(app.actions, [])
    app.process.active = false
    await app.runRuntimeAction('all')
    assert.deepEqual(app.actions, [['install_runtimes', late, app.config.paths.larpExe]])
    assert.deepEqual(pending(), [])
    await app.runRuntimeAction('all')
    assert.equal(app.actions.length, 1, 'a verified runtime is not requested twice')
    app.saveTitleSetting('frame_warp', 'off')
    assert.deepEqual(app.writes[1], { frame_warp: 'off' })
    assert.deepEqual(app.values, { ...before, frame_warp: 'off' })
  }
})

test('A failed runtime integrity check keeps the package pending without touching user settings', async () => {
  const app = session('GeForce RTX 3060', { frame_warp: 'on', frame_warp_reach: '1.9' })
  const before = { ...app.values }
  app.packages.find(pkg => pkg.id === late).status = 'Installed' // present but not verified
  app.failure = new Error('SHA-256 mismatch for nvngx_latewarp.dll')
  await app.runRuntimeAction('all')
  assert.deepEqual(app.actions.map(([cmd, id]) => [cmd, id]), [['install_runtimes', late], ['runtime_status', undefined]])
  assert.match(app.errors.join('\n'), /SHA-256 mismatch/)
  assert.equal(app.runtimeBusy, false)
  assert.deepEqual(app.selectedRuntimes().pending.map(pkg => pkg.id), [late])
  assert.deepEqual(app.values, before)
  assert.deepEqual(app.writes, [])
})

test('A migrated On preference remains switchable off after moving the installation to a GTX', () => {
  const app = session('NVIDIA GeForce GTX 1080 Ti', { frame_warp: 'on' })
  assert.ok(app.selectedRuntimes().optional.some(pkg => pkg.id === late))
  assert.equal(app.getFieldDimState('frame_warp').disabled, false)
  assert.equal(app.getFieldDimState('frame_warp_reach').disabled, true)
  app.saveTitleSetting('frame_warp', 'off')
  assert.deepEqual(app.writes, [{ frame_warp: 'off' }])
  assert.equal(app.getFieldDimState('frame_warp').disabled, true)
})

// These checks cover source contracts shared across languages, not a GPU run.
test('PowerShell and the launcher pin the same single optional 310.7 DLL, not a replacement EXE', () => {
  const base = 'https://github.com/skuza-oss/vodka-runtimes/releases/download/latewarp-310.7'
  const pin = '4cd075c1602458f731480db39c8c84965fb15c36e77c5ecc3304a6c199a893d2'
  const rust = read('launcher/src-tauri/src/runtimes.rs').split('id: "dlss-latewarp",')
  const ps = read('scripts/get-runtimes.ps1').split(/^\s*DLSSLATEWARP\s*=\s*@\{/m)
  assert.equal(rust.length, 2)
  assert.equal(ps.length, 2)
  const pkg = rust[1].split('\n    },')[0]
  const component = ps[1].split('\n    }')[0]
  assert.ok(pkg.includes('base: "' + base + '"') && pkg.includes('folder: "dlss"'))
  assert.ok(component.includes("Base = '" + base + "'") && component.includes("Folder = 'dlss'"))
  assert.ok(component.includes("Signer = 'NVIDIA Corporation'"))
  assert.equal(pkg.match(/Member::new\(/g)?.length, 1)
  assert.equal(component.match(/New-RuntimeFile /g)?.length, 1)
  assert.equal(pkg.match(/Member::new\(\s*"nvngx_latewarp\.dll",\s*"",\s*"([a-f0-9]{64})"/)?.[1], pin)
  assert.equal(component.match(/New-RuntimeFile 'nvngx_latewarp\.dll' '([a-f0-9]{64})'/)?.[1], pin)
  const defaults = ps[0].match(/\$Components\s*=\s*@\(([^)]*)\)/)?.[1]
  assert.match(defaults, /'DLSS'/)
  assert.doesNotMatch(defaults, /DLSSLATEWARP/)
})

test('Runtime updates keep the independent application channel and v0.8.2 shader formats', () => {
  const updater = read('launcher/src-tauri/src/updater.rs')
  assert.ok(updater.includes('pub const REPO: &str = "RainCherb/VODKA-0.8-NVIDIA-ver";'))
  assert.doesNotMatch(updater, /skuza-oss\/vodka-runtimes|nvngx_latewarp\.dll/)
  for (const asset of ['vodka-win64.zip', 'SHA256SUMS.txt']) assert.ok(updater.includes('"' + asset + '"'))
  const gpu = 'crates/larp-gpu/src/'
  assert.match(read(gpu + 'shader_cache.rs'), /const MAGIC:[^\n]+b"VSH5";/)
  assert.match(read(gpu + 'pipeline/blobs.rs'), /const TAG:[^\n]+b"VICBLOB1";/)
  const manifest = read(gpu + 'pipeline/manifest.rs')
  assert.match(manifest, /const MAGIC:[^\n]+b"VICMAN02";/)
  const names = manifest.match(/const RUNTIME_ONLY:[^=]+=\s*&\[([^\]]+)\];/)?.[1]
  assert.ok(names?.includes('"LARP_RAIN_FIX"') && names.includes('"LARP_LATEWARP_PATH"'))
  assert.match(manifest, /const RUNTIME_ONLY_PREFIXES:[^=]+=\s*\[[^\]]*"LARP_FRAME_WARP"[^\]]*\];/)
})
