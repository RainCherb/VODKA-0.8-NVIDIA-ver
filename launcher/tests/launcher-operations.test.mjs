import assert from 'node:assert/strict'
import { setImmediate as tick } from 'node:timers/promises'
import test from 'node:test'
import { Script } from 'node:vm'
import ts from 'typescript'
import { pathFields } from '../src/controls.ts'
import { launcherScript, statements } from './launcher-source.mjs'

// Real delegated handlers, with gated IPC so a test can choose the order
// of validation, native writes, user input, and arrivals from an old core.
const names = [
  'savePath', 'changePath', 'saveConfig', 'refreshSettings', 'flushSettingWrites', 'flushPendingWrites',
  'persistBindings', 'bindingPaths', 'scheduleBindingsSave', 'applyBindings', 'recommendedPreset',
  'waitForPathEdits', 'launchProcess', 'applySetupFix', 'saveTitleSetting', 'refreshMods',
  'chooseModFolder', 'setMod', 'runAction', 'installRuntimeIds', 'runRuntimeAction', 'refreshRuntimes',
]
const handlers = statements.filter(node => ts.isFunctionDeclaration(node) && names.includes(node.name?.text))
assert.equal(handlers.length, names.length)
const script = new Script(launcherScript(handlers.map(node => node.getText()).join('\n')), { filename: 'launcher:operations' })

function fixture() {
  const calls = []
  const state = {
    calls, config: {
      paths: { dataDir: 'old', bindings: 'old.ini', shaderReplace: 'pack1', larpExe: 'core.exe', modsDir: 'mods' },
      launch: { mfgUnlocker: 'old.dll', disableNativeMods: false },
    },
    definitions: new Map(), segmentedTitleControls: {}, titleSwitchOff: {}, formatChoiceLabel: String,
    setupResults: {}, hardware: { vramBytes: 6 * 2 ** 30 }, settingValue: key => state.values[key],
    requiredSetupFailure() {}, pathsReady: () => true, telemetry: {}, setPlayWhenDone() {}, modsRequest: 0,
    pathFields, tab: 'Settings', settingsTab: 'folders', structuredClone, t: String, el() {},
    updateRevision: 0, updateInstalling: false, savingCount: 0, flashSaved() {}, updateSyncPill() {},
    bindingsQueue: Promise.resolve(), settingsQueue: Promise.resolve(), configQueue: Promise.resolve(),
    settingsRequest: 0, pendingSettingWrites: {}, values: { frame_rate: '30' }, window: { clearTimeout() {}, setTimeout() { return 1 } },
    bindingsRevision: 0, bindingsSource: { path: 'old.ini' }, bindingsState: { keys: { A: ['X'] } },
    saveSourcesRequest: 0, saveSources: [{ dataDir: 'previous-import' }],
    setNotice(message) { state.notice = message }, reportSaveFailure(error) { state.lastSaveFailure = { error } },
    drawSettingsTabContent() {}, refreshReady() {}, refreshBindings() {}, renderPane() {}, updateChrome() {},
    updateLocksClose: () => false, getCurrentWindow: () => ({ close() { calls.push(['close']) } }),
    isBusyProcess: () => false, runtimeRequest: 0, runtimesChecked: false, packages: [], drawRuntimeProgress() {},
    open() { return state.picker }, async invoke(command, args) {
      calls.push([command, structuredClone(args)])
      if (command === 'save_bindings') return { source: args.expected, bindings: args.bindings }
      if (command === 'start_process') return
      if (command === 'list_mods') return { folders: [args.config.paths.larpExe] }
      if (command === 'check_path') return state.validation
      if (command === 'check_mods_dir') return args.path
      if (command === 'save_config') return state.write
      if (command === 'load_settings') return { frame_rate: '60' }
      if (command === 'save_settings') return state.ini
      if (command === 'install_runtimes' || command === 'import_runtime') return state.install
      if (command === 'runtime_status') return state.status
      assert.fail('Unexpected command ' + command)
    },
  }
  script.runInNewContext(state)
  return state
}

test('rejected path edits never change active saves, bindings, overrides or queued config writes', async () => {
  for (const [key, value] of [['dataDir', 'new'], ['bindings', 'new.ini'], ['shaderReplace', 'pack2'], ['mfgUnlocker', 'new.dll']]) {
    const s = fixture()
    const before = structuredClone(s.config)
    const write = Promise.withResolvers()
    s.write = write.promise
    const action = s.changePath(key, value)
    await tick()
    const staged = s.calls.find(([id]) => id === 'save_config')[1].config
    const field = key === 'mfgUnlocker' ? 'launch' : 'paths'
    assert.equal(staged[field][key], value)
    const queued = s.saveConfig()
    s.write = undefined
    write.reject('Read-only')
    assert.equal(await action, false)
    await queued
    assert.deepEqual(s.config, before, key)
    assert.equal(s.calls.at(-1)[1].config[field][key], before[field][key])
    assert.equal(s.bindingsSource.path, 'old.ini')
    assert.deepEqual(s.bindingsState.keys.A, ['X'])
    assert.equal(s.saveSources[0].dataDir, 'previous-import')
    assert.equal(s.saveSourcesRequest, 0)
  }
})

test('changing data directories immediately loads the new INI instead of waiting for the periodic poll', async () => {
  const s = fixture()
  assert.equal(await s.changePath('dataDir', 'new'), true)
  assert.equal(s.config.paths.dataDir, 'new')
  assert.equal(s.values.frame_rate, '60')
  assert.deepEqual(s.calls.filter(([cmd]) => cmd === 'load_settings'), [['load_settings', { dataDir: 'new' }]])
  assert.equal(s.saveSources, null)
})

test('a late path check cannot overwrite the more recent selected directory', async () => {
  const s = fixture()
  const check = Promise.withResolvers()
  s.validation = check.promise
  const older = s.changePath('dataDir', 'intermediate')
  s.validation = undefined
  assert.equal(await s.changePath('dataDir', 'current'), true)
  check.resolve()
  assert.equal(await older, false)
  assert.equal(s.config.paths.dataDir, 'current')
  assert.equal(s.calls.filter(([cmd]) => cmd === 'save_config').length, 1)
})

test('a rejected mod change is not persisted by another configuration write waiting behind it', async () => {
  for (const field of ['modsDir', 'disableNativeMods']) {
    const s = fixture()
    const write = Promise.withResolvers()
    s.write = write.promise
    s.picker = 'other-mods'
    const edit = field === 'modsDir' ? s.chooseModFolder(false) : s.setMod({ kind: 'native' }, false)
    await tick()
    const unrelated = s.saveConfig()
    s.write = undefined
    write.reject('Read-only')
    await assert.rejects(edit, /Read-only/)
    await unrelated
    const persisted = s.calls.at(-1)[1].config
    assert.equal(persisted.paths.modsDir, 'mods')
    assert.equal(persisted.launch.disableNativeMods, false)
  }
})

test('window close waits for the debounced INI save and remains open on write failure', async () => {
  for (const success of [true, false]) {
    const s = fixture()
    s.settingsTab = 'graphics'
    s.refreshSettingsViewPreservingFocus = () => {}
    s.settingFlushTimer = 12
    s.pendingSettingWrites = { gamma: '15' }
    const write = Promise.withResolvers()
    s.ini = write.promise
    const closing = s.runAction('win-close')
    await tick()
    assert.deepEqual(s.calls, [['save_settings', { dataDir: 'old', changes: { gamma: '15' } }]])
    if (success) {
      write.resolve({ gamma: '15' })
      await closing
      assert.equal(s.calls.at(-1)[0], 'close')
    } else {
      write.reject('Read-only')
      await assert.rejects(closing, /Read-only/)
      assert.equal(s.calls.some(([cmd]) => cmd === 'close'), false)
    }
  }
})

test('switching cores invalidates older runtime results and stops the old install batch', async () => {
  for (const action of ['all', 'single', 'import']) {
    const s = fixture()
    const request = Promise.withResolvers()
    s.install = request.promise
    s.picker = ['example.zip']
    const pending = action === 'all' ? s.installRuntimeIds(['sdl', 'streamline'])
      : action === 'single' ? s.runRuntimeAction('sdl') : s.runRuntimeAction('import', 'sdl')
    await tick()
    s.config.paths.larpExe = 'other/core.exe'
    s.status = [{ id: 'sdl', status: 'Missing' }]
    await s.refreshRuntimes()
    request.resolve([{ id: 'sdl', status: 'Verified' }])
    await pending
    assert.deepEqual(s.packages, s.status)
    assert.equal(s.runtimeBusy, false)
    assert.equal(s.calls.filter(([cmd]) => cmd !== 'runtime_status').length, 1)
    assert.equal(s.notice, undefined)
  }
})

test('a native runtime picker cannot import a selection to a different core or revision', async () => {
  for (const reason of ['core', 'revision']) {
    const s = fixture()
    const pick = Promise.withResolvers()
    s.picker = pick.promise
    const pending = s.runRuntimeAction('import', 'sdl')
    if (reason === 'core') s.config.paths.larpExe = 'other/core.exe'
    else s.updateRevision++
    pick.resolve(['example.zip'])
    await pending
    assert.deepEqual(s.calls, [])
  }
})

test('launch and close join pending path validation, including a rejected edit', async () => {
  for (const command of ['play', 'shaders', 'close']) {
    for (const valid of [true, false]) {
      const s = fixture(), check = Promise.withResolvers()
      s.validation = check.promise
      const editing = s.changePath('dataDir', 'new')
      const action = command === 'close' ? s.runAction('win-close') : s.launchProcess(command)
      await tick()
      assert.deepEqual(s.calls.map(([id]) => id), ['check_path'], command)
      if (valid) check.resolve()
      else check.reject('invalid directory')
      assert.equal(await editing, valid)
      await action
      const invoked = s.calls.filter(([id]) => id === 'start_process' || id === 'close')
      assert.equal(invoked.length, valid ? 1 : 0)
      if (valid && command !== 'close') assert.equal(invoked[0][1].config.paths.dataDir, 'new')
      if (!valid) assert.equal(s.notice, 'invalid directory')
    }
  }
})

test('reverting a path while its replacement is being written restores the original value on disk', async () => {
  for (const [key, value] of [['dataDir', 'new'], ['bindings', 'custom.ini'], ['shaderReplace', 'shader2'], ['mfgUnlocker', 'new.dll']]) {
    const s = fixture(), write = Promise.withResolvers()
    const field = key === 'mfgUnlocker' ? 'launch' : 'paths'
    const old = s.config[field][key]
    s.write = write.promise
    const edit = s.changePath(key, value)
    await tick()
    const revert = s.changePath(key, old)
    write.resolve()
    await Promise.all([edit, revert])
    assert.equal(s.config[field][key], old, key)
    assert.deepEqual(s.calls.filter(([id]) => id === 'save_config').map(([,args]) => args.config[field][key]), [value, old])
  }
})

test('a late slider edit stays with the old INI while the data directory commit is pending', async () => {
  const s = fixture(), write = Promise.withResolvers(), ini = Promise.withResolvers()
  s.write = write.promise
  s.ini = ini.promise
  const change = s.changePath('dataDir', 'new')
  await tick()
  s.saveTitleSetting('gamma', '15', 'Gamma', 180)
  write.resolve()
  await tick()
  ini.resolve({ gamma: '15' })
  await change
  await s.flushPendingWrites()
  assert.deepEqual(s.calls.filter(([id]) => id === 'save_settings'),
    [['save_settings', { dataDir: 'old', changes: { gamma: '15' } }]])
  assert.deepEqual(s.values, { frame_rate: '60' })
})

test('recommended settings do not report success when the texture INI update fails', async () => {
  for (const fail of [true, false]) {
    const s = fixture(), ini = Promise.withResolvers()
    s.config.launch.console = 'series-s'
    s.ini = ini.promise
    const fixed = s.applySetupFix('preset')
    if (fail) ini.reject('Read-only')
    else ini.resolve({ texture_detail: '2 levels down' })
    assert.equal(await fixed, !fail)
    assert.equal(s.setupResults.preset, fail ? 'Read-only' : 'Recommended settings applied.')
  }
})

test('a core change refreshes the Mods page even if it opened during path validation', async () => {
  const s = fixture(), check = Promise.withResolvers()
  s.validation = check.promise
  s.mods = { folders: ['core.exe'] }
  const editing = s.changePath('larpExe', 'other/core.exe')
  s.tab = 'Mods'
  check.resolve()
  assert.equal(await editing, true)
  await tick()
  assert.deepEqual(s.mods.folders, ['other/core.exe'])
})

test('a fast path rejection preceding the click cancels only the first launch or close', async () => {
  for (const command of ['play', 'close']) {
    const s = fixture()
    const run = () => command === 'close' ? s.runAction('win-close') : s.launchProcess(command)
    s.validation = Promise.reject('Bad path')
    assert.equal(await s.changePath('dataDir', 'invalid'), false)
    await tick()
    await run()
    assert.equal(s.notice, 'Bad path')
    assert.deepEqual(s.calls.map(([id]) => id), ['check_path'])
    await run()
    assert.equal(s.calls.at(-1)[0], command === 'close' ? 'close' : 'start_process')
  }
})

test('a late sensitivity adjustment is written to the previous bindings file before reloading', async () => {
  for (const [key, next] of [['dataDir', 'new'], ['gameDir', 'game2'], ['bindings', 'custom.ini']]) {
    const s = fixture(), write = Promise.withResolvers()
    s.config.paths.bindings = ''
    s.config.paths.gameDir = 'game'
    s.write = write.promise
    const change = s.changePath(key, next)
    await tick()
    s.bindingsState.aimSensitivity = 0.003
    s.scheduleBindingsSave()
    write.resolve()
    await change
    await s.flushPendingWrites()
    const saved = s.calls.filter(([id]) => id === 'save_bindings')
    assert.equal(saved.length, 1)
    assert.equal(saved[0][1].bindings.aimSensitivity, 0.003)
    assert.equal(saved[0][1].dataDir, 'old')
    assert.equal(saved[0][1].gameDir, 'game')
    assert.equal(saved[0][1].bindingsPath, '')
    assert.equal(s.config.paths[key], next)
  }
})
