import { gameTabPathKeys, pathFields, pathsReady } from './controls'
import { setNotice } from './feedback'
import { t } from './i18n'
import { persistBindings, refreshBindings } from './pages/keybinds'
import { refreshMods } from './pages/mods'
import { updateFactsBar } from './pages/play'
import { refreshSaveSources } from './pages/saves'
import { drawSettingsTabContent, flushPendingWrites } from './pages/settings'
import { refreshRuntimes } from './pages/system'
import { refreshSettings, saveConfig } from './persistence'
import { el, pathIndicator } from './render'
import { state, type CacheEdit } from './state'
import { type Paths } from './types'
import { views } from './views'
import { invoke } from '@tauri-apps/api/core'
import { open } from '@tauri-apps/plugin-dialog'

async function refreshReady(): Promise<void> {
  const allKeys: (keyof Paths)[] = ['gameDir', 'larpExe', 'dataDir', 'cacheDir', 'bindings', 'shaderReplace']
  const snapshot = allKeys.map(k => state.config.paths[k])

  const game = state.config.linux?.gameFile || state.config.paths.gameDir
  const results = await Promise.allSettled(
    allKeys.map((key, i) => key === 'gameDir' && snapshot[i] && (!state.ready || state.firstRunPending)
      ? invoke<string | null>('inspect_game_dir', { path: game })
      : invoke<void>('check_path', { key, path: key === 'gameDir' ? game : snapshot[i] })),
  )

  if (game !== (state.config.linux?.gameFile || state.config.paths.gameDir)) return
  if (allKeys.some((k, i) => state.config.paths[k] !== snapshot[i])) return

  const wasReady = state.ready
  allKeys.forEach((key, i) => {
    const field = pathFields.find(f => f.key === key)!
    const raw = snapshot[i]
    const res = results[i]
    if (res.status === 'fulfilled') {
      if (field.optional && !raw) {
        state.pathStates[key] = { state: 'optional', detail: key === 'shaderReplace' ? 'Auto' : 'Optional' }
      } else {
        state.pathStates[key] = { state: 'ok', detail: field.optional ? 'Active' : 'Ready' }
        if (key === 'gameDir' && res.value) state.pathStates[key].version = res.value
      }
    } else {
      const reason = String(res.reason ?? 'Invalid path')
      state.pathStates[key] = {
        state: raw ? 'error' : 'missing',
        detail: raw ? reason : 'Not set',
      }
    }
  })

  state.ready = pathsReady('play', state.pathStates)
  if (!state.ready) state.firstRunPending = true
  if (state.tab === 'Play' && (wasReady !== state.ready || state.firstRunPending)) {
    views.renderPane()
  } else if (state.tab === 'Play') {
    updateFactsBar()
    views.updateChrome()
  } else {
    if (state.tab === 'Settings' && state.settingsTab === 'advanced') drawSettingsTabContent()
    if (state.tab === 'Settings' && (state.settingsTab === 'folders' || state.search || state.changedOnly)) {
      // A blur can finish validation between mousedown and click. Leave the
      // controls mounted and refresh only the path indicators.
      for (const key of gameTabPathKeys) {
        const status = pathIndicator(key)
        const dot = el('path-dot-' + key)
        const label = el('path-state-' + key)
        if (dot) dot.className = status.dot
        if (label) {
          label.className = status.label
          label.textContent = status.detail
        }
        el('path-' + key)?.setAttribute('aria-invalid', String(status.invalid))
      }
    }
    views.updateChrome()
  }
}

function changePath(key: keyof Paths | 'mfgUnlocker', value: string): Promise<boolean> {
  if (state.updateInstalling) return Promise.resolve(false)
  // The change event on blur precedes Play, Prepare and Close. Validation
  // is asynchronous and has not necessarily reached the config queue yet.
  if (state.pathFailure?.key === key) state.pathFailure = undefined
  const pending = state.pathEdits ??= new Map()
  const edit: CacheEdit | undefined = key === 'cacheDir' ? { value } : undefined
  if (edit) state.cacheEdit = edit
  const result = savePath(key, value, edit)
  if (edit) edit.saved = result
  pending.set(key, result)
  const clear = () => { if (pending.get(key) === result) pending.delete(key) }
  void result.then(clear, clear)
  return result
}

async function waitForPathEdits(profileOnly = false): Promise<boolean> {
  let valid = true
  while (state.pathEdits?.size) {
    const edits = [...state.pathEdits].filter(([key]) => !profileOnly || key === 'larpExe')
    if (!edits.length) break
    if (!(await Promise.all(edits.map(([, result]) => result))).every(Boolean)) valid = false
  }
  // An immediate validation failure may arrive between blur and click.
  const failed = state.pathFailure
  if (failed && (!profileOnly || failed.key === 'larpExe')) {
    state.pathFailure = undefined
    if (failed.notice === state.notice) return false
  }
  return valid
}

async function savePath(key: keyof Paths | 'mfgUnlocker', value: string, edit?: CacheEdit): Promise<boolean> {
  const revision = state.updateRevision
  // Two checks of different fields can finish in any order. Within a field,
  // ignore a late verdict, including after reverting to the previous value.
  const checks = state.pathChecks ??= {}
  const check = checks[key] = Symbol()
  // A revert to the on-screen old value is not a no-op if a different
  // value for this field has already been submitted to the native writer.
  if (!edit && state.pathEdits?.has(key) && state.savingCount > 0) {
    await state.configQueue
    if (checks[key] !== check || revision !== state.updateRevision) return false
  }
  const previous = key === 'mfgUnlocker' ? state.config.launch.mfgUnlocker : state.config.paths[key]
  const original = el<HTMLInputElement>('path-' + key)
  const syncInput = (next: string) => {
    const input = edit ? el<HTMLInputElement>('path-cacheDir') : original
    if (input) input.value = input.title = next
  }
  const pending = edit && state.cacheWrite
  if (edit && pending) {
    try {
      await pending.done
    } catch {
      if (edit !== state.cacheEdit || revision !== state.updateRevision) return false
      if (value === pending.value) {
        syncInput(edit.value = state.config.paths.cacheDir)
        return false
      }
    }
    if (edit !== state.cacheEdit || revision !== state.updateRevision) return false
  }
  if (!(key === 'gameDir' && state.config.linux?.gameFile) && value === (edit ? state.config.paths.cacheDir : previous)) {
    if (edit) {
      syncInput(value)
      await refreshReady()
      return edit === state.cacheEdit && revision === state.updateRevision && state.pathStates.cacheDir.state === 'ok'
    }
    return true
  }
  let saved = false
  try {
    let gameFile: string | undefined
    if (key === 'gameDir' && state.config.linux) {
      const resolved = await invoke<[string, string]>('resolve_game_path', { path: value })
      value = resolved[0]
      gameFile = resolved[1]
    } else await invoke<void>('check_path', { key, path: value })
    if (checks[key] !== check) return false
    if (revision === state.updateRevision && (key === 'dataDir' || key === 'bindings' || key === 'gameDir')) {
      await flushPendingWrites()
    }
    if (checks[key] !== check || (edit && edit !== state.cacheEdit)) return false
    if (revision !== state.updateRevision) {
      syncInput(key === 'mfgUnlocker' ? state.config.launch.mfgUnlocker : state.config.paths[key])
      return false
    }
    // Without a chosen file, the bindings file follows the game and data folders.
    const reloadBindings = key === 'bindings' || key === 'gameDir' ||
      (key === 'dataDir' && state.config.paths.bindings !== state.bindingsSource?.path)
    const oldPaths = { ...state.config.paths }
    const invalidateBindings = () => {
      // Capture late mouse edits before dropping the old bindings state.
      if (state.bindingsSaveTimer !== undefined) void persistBindings(t('Saved'), false, oldPaths)
      state.bindingsRevision++
      state.bindingsState = undefined
      state.bindingsSource = undefined
      state.bindingsLoading = false
      state.capturingBind = null
    }
    syncInput(value)
    setNotice()
    const label = key === 'mfgUnlocker' ? t('Custom MFG DLL') : pathFields.find(f => f.key === key)?.label
    if (edit) {
      const done = saveConfig(label, { key: 'cacheDir', value })
      state.cacheWrite = { value, done }
      try {
        await done
      } finally {
        state.cacheWrite = undefined
        if (!state.cacheEdit) syncInput(state.config.paths.cacheDir)
      }
    } else if (key === 'dataDir') {
      // Hide old destinations even if the user reached Saves during validation.
      // Do not expose a new import target until the configuration is durable.
      state.switchingDataDir = true
      try {
        if (state.tab === 'Saves') views.renderPane()
        await saveConfig(label, { key, value })
      } finally {
        state.switchingDataDir = false
        if (state.tab === 'Saves' && state.config.paths.dataDir !== value) views.renderPane()
      }
    } else {
      await saveConfig(label, key === 'mfgUnlocker' ? { key, value } : { key, value, gameFile })
    }
    saved = true
    if (edit && (edit !== state.cacheEdit || revision !== state.updateRevision)) return false

    // Drop the previous profile's view only once the native write commits.
    // Until then a failed edit must leave the current sources and INI intact.
    if (reloadBindings) invalidateBindings()
    if (key === 'dataDir') {
      state.settingsRequest++
      state.settingsLoaded = false
      state.values = {}
      state.saveSourcesRequest++
      state.saveSources = null
      if (state.tab === 'Saves') {
        views.renderPane()
        void refreshSaveSources()
      } else if (state.firstRunPending) {
        void refreshSaveSources().then(() => {
          if (state.tab === 'Play' && state.firstRunPending) views.renderPane()
        })
      }
      // saveConfig resolves before its finally handler decrements savingCount;
      // refreshing earlier is a no-op until the next background poll.
      await Promise.all([state.configQueue, state.settingsQueue, state.bindingsQueue])
      if (state.config.paths.dataDir !== value) return false
      await refreshSettings()
      if (state.config.paths.dataDir !== value) return false
      if (previous) {
        setNotice(t('Data folder changed. Your saves remain in "{0}". Open Saves to import them here.', previous))
      }
    }
    if (reloadBindings) await refreshBindings()
    if (key === 'larpExe') {
      state.mods = undefined
      if (state.tab === 'Mods') {
        views.renderPane()
        void refreshMods()
      }
      state.packages = []
      state.runtimesChecked = false
      state.runtimeRequest++
      void refreshRuntimes(state.tab === 'System')
    }
    if (state.tab === 'Settings' && !edit) drawSettingsTabContent()
    await refreshReady()
    return !edit || state.pathStates.cacheDir.state === 'ok'
  } catch (error) {
    if (checks[key] !== check) return false
    if (edit && (edit !== state.cacheEdit || revision !== state.updateRevision)) return false
    if (edit && !saved) syncInput(edit.value = state.config.paths.cacheDir)
    else if (!edit && (key === 'mfgUnlocker' ? state.config.launch.mfgUnlocker : state.config.paths[key]) === previous) syncInput(previous)
    setNotice(error, true)
    if (!edit) state.pathFailure = { key, notice: state.notice }
    return false
  }
}

async function pickPath(key: keyof Paths | 'mfgUnlocker'): Promise<boolean | undefined> {
  if (state.updateInstalling || (key === 'larpExe' && state.boot?.platform && !state.boot.platform.pickers.some(([id]) => id === key))) return
  const revision = state.updateRevision
  const before = key === 'cacheDir' ? state.cacheEdit : undefined
  const field = pathFields.find(f => f.key === key)
  const ext = key === 'mfgUnlocker' ? 'dll' : field?.ext
  const locatingCore = key === 'larpExe' && state.firstRunPending
  const current = key === 'mfgUnlocker' ? state.config.launch.mfgUnlocker : state.config.paths[key]
  const chosen = await open({
    title: locatingCore ? t('Locate core') : t('Select {0}', t(field?.label ?? 'MFG-Unlocker DLL')),
    directory: !ext,
    multiple: false,
    defaultPath: current || undefined,
    filters: ext && !locatingCore ? [{ name: t('{0} files', ext.toUpperCase()), extensions: [ext] }] : undefined,
  })
  if (key === 'cacheDir' && state.cacheEdit !== before) return
  if (revision !== state.updateRevision || typeof chosen !== 'string') return
  if (chosen === current && !state.config.linux?.gameFile && (key === 'gameDir' || key === 'larpExe')) {
    await refreshReady()
    return state.pathStates[key].state === 'ok'
  }
  return changePath(key, chosen)
}

export { changePath, pickPath, refreshReady, waitForPathEdits }
