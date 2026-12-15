import { backendText } from './backend-text'
import { icons } from './controls'
import { setNotice } from './feedback'
import { t } from './i18n'
import { flushPendingWrites } from './pages/settings'
import { el, formatBytes, isBusyProcess, tx } from './render'
import { state } from './state'
import { type UpdateInfo } from './types'
import { esc } from './ui'
import { views } from './views'
import { invoke } from '@tauri-apps/api/core'

const updateChannel = 'RainCherb/VODKA-0.8-NVIDIA-ver'
const laterKey = `vodka.updateLater:${updateChannel}`

// IPC sends a tag only, never a URL from a release or a user-supplied path
// for the release source. Reject a mixed/old channel before offering it.
function onUpdateChannel(info: UpdateInfo): boolean {
  const page = `https://github.com/${updateChannel}/releases`
  const tag = 'v' + info.latestVersion
  return info.source === 'GitHub' && /^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.test(tag)
    && info.releaseUrl === `${page}/tag/${tag}`
    && info.assetUrl === `${page}/download/${tag}/vodka-win64.zip`
    && info.checksumsUrl === `${page}/download/${tag}/SHA256SUMS.txt`
}

function dismissUpdate(): void {
  const version = state.updateInfo?.latestVersion
  if (!version) return
  state.dismissedVersion = version
  try { localStorage.setItem(laterKey, version) } catch { /* session only */ }
  drawUpdateUi()
  el('rail-update-btn')?.focus({ preventScroll: true })
}

function updateBusy(): boolean {
  return isBusyProcess() || state.runtimeBusy || state.modsBusy || !!state.setupBusy || state.updateInstalling
}

function releaseSummary(info: UpdateInfo): string {
  const lines = info.notes.split(/\r?\n/).map(line => line.trim())
  const first = lines.find(line => line && !line.startsWith('#') && !line.startsWith('<!--'))
  return (first ?? info.releaseName).replace(/^[-*+]\s+/, '').replace(/\[([^\]]+)\]\([^)]+\)/g, '$1').replace(/[*\x60]/g, '')
}

function updateMenu(): string {
  return `<button type="button" class="rail-update-btn" id="rail-update-btn" popovertarget="update-menu"
      aria-label="${tx('VODKA version')}"></button>
    <div class="action-menu" popover id="update-menu" role="group" aria-label="${tx('VODKA update')}">
      <p>${tx('Installed v{0}', state.boot.appVersion)}</p>
      <p><bdi dir="ltr">VODKA 0.8 - NVIDIA ver.</bdi><br>
        ${state.boot.launcherBuild ? `${tx('Launcher')}: <bdi dir="ltr">${esc(state.boot.launcherBuild)}</bdi><br>` : ''}
        ${tx('VODKA core')}: <bdi dir="ltr" id="selected-core-path"></bdi><br>
        ${tx('Updates')}: <bdi dir="ltr">${updateChannel}</bdi></p>
      ${state.boot.platform?.updateMode === 'manual' ? `
      <p>${tx('Download {0} and extract it into a new folder.', state.boot.platform.archive)}</p>` : `
      <p>${tx('Checks at startup. Downloads only after confirmation.')}</p>
      <button type="button" data-action="review-update" id="menu-update" hidden></button>
      <button type="button" data-action="check-update" id="menu-check">${icons.refresh}${tx('Check for updates')}</button>
      <p role="status" id="update-result" hidden></p>
      <button type="button" data-action="previous-versions" id="menu-versions">${icons.revert}${tx('Other versions')}</button>`}
      <button type="button" data-action="open-link" data-link="releases">${icons.download}${tx('Open releases')}</button>
    </div>`
}

function drawUpdateUi(): void {
  const close = document.querySelector<HTMLButtonElement>('[data-action="win-close"]')
  if (close) close.disabled = updateLocksClose()
  const info = state.updateInfo
  const available = state.boot.platform?.updateMode !== 'manual' && info?.updateAvailable ? info : null
  const version = state.boot.appVersion
  // Re-read the selected file on every opening. It is not necessarily the
  // launcher’s sibling, and the launcher version does not identify this file.
  const selected = el('selected-core-path')
  if (selected) selected.textContent = state.config.paths.larpExe || t('Beside the launcher')
  const rail = el<HTMLButtonElement>('rail-update-btn')
  if (rail) {
    rail.disabled = state.updateInstalling
    rail.classList.toggle('has-update', !!available)
    const label = state.updateInstalling ? t('Updating…') : state.updateChecking ? t('Checking…')
      : available ? t('Update v{0}', available.latestVersion) : t('Updates')
    rail.innerHTML = `<bdi dir="ltr" class="rail-update-ver">v${esc(version)}</bdi><span class="rail-update-label">${esc(label)}</span>
      ${available ? `<span class="compact-update">${icons.download}<bdi dir="ltr">v${esc(available.latestVersion)}</bdi></span>` : ''}`
    rail.title = `VODKA v${version} · ${available ? t('Update v{0}', available.latestVersion) : label}`
    rail.setAttribute('aria-label', rail.title)
  }
  const review = el<HTMLButtonElement>('menu-update')
  if (review) {
    review.hidden = !available
    review.disabled = updateBusy() || state.updateChecking
    if (available) review.innerHTML = icons.download + tx('Update v{0}', available.latestVersion)
  }
  const check = el<HTMLButtonElement>('menu-check')
  if (check) check.setAttribute('aria-disabled', String(state.updateCheckFeedback || state.updateInstalling))
  const versions = el<HTMLButtonElement>('menu-versions')
  if (versions) versions.disabled = updateBusy()
  const progress = el('update-progress')
  if (progress) {
    progress.hidden = !state.updateInstalling
    if (state.updateInstalling) drawInstallProgress(progress)
  }
  const banner = el('update-banner')
  if (!banner) return
  banner.hidden = !available || !state.ready || !!state.process?.active || state.updateInstalling ||
    available.latestVersion === state.dismissedVersion
  if (!available || banner.hidden) return
  if (banner.dataset.version !== available.latestVersion) {
    banner.dataset.version = available.latestVersion
    banner.innerHTML = `
      <div class="update-banner-head">
        ${icons.download}
        <div class="update-banner-copy">
          <strong>${tx('VODKA {0} is available', available.latestVersion)}</strong>
          <small>${esc(releaseSummary(available))}</small>
        </div>
        <div class="update-banner-actions">
          <button type="button" class="btn sm ghost" data-action="dismiss-update">${tx('Later')}</button>
          <button type="button" class="btn sm primary" data-action="review-update">${tx('Update')}</button>
        </div>
      </div>`
  }
  banner.querySelector<HTMLButtonElement>('[data-action="review-update"]')!.disabled = updateBusy() || state.updateChecking
}

function drawInstallProgress(banner: HTMLElement): void {
  const p = state.updateProgress
  const msg = p?.message ? backendText(p.message) : t('Preparing update…')
  const hasTotal = p?.total != null && p.total > 0
  const pct = hasTotal ? Math.min(100, Math.round((p!.bytes / p!.total!) * 100)) : null
  const detail =
    p?.stage === 'downloading' && hasTotal
      ? `${t('{0} / {1}', formatBytes(p.bytes), formatBytes(p.total!))} (${pct}%)`
      : p?.stage === 'downloading' && p.bytes > 0
        ? formatBytes(p.bytes)
        : ''
  banner.innerHTML = `
    <div class="update-banner-head">
      <div class="update-banner-copy">
        <strong>${esc(msg)}</strong>
        ${detail ? `<small>${esc(detail)}</small>` : ''}
      </div>
    </div>
    <div class="update-banner-track${pct == null ? ' indeterminate' : ''}">
      <div class="update-banner-fill" style="width:${pct ?? 35}%"></div>
    </div>`
}

function showCheckResult(text: string, error = false, quiet = false): void {
  const result = el('update-result')
  if (!result) return
  result.hidden = false
  result.classList.toggle('error', error)
  result.textContent = text
  if (!quiet && !el('update-menu')?.matches(':popover-open')) setNotice(text, error)
}

async function checkForUpdates(manual: boolean): Promise<void> {
  if (state.boot?.platform?.updateMode === 'manual') return
  if (state.updateInstalling || state.updateCheckFeedback || (!manual && state.updateInfo)) return
  // A click during the automatic startup check should join that request,
  // not vanish or start a second request whose result can race the first.
  if (manual) {
    state.updateCheckFeedback = true
    showCheckResult(t('Checking…'), false, true)
  }
  if (state.updateChecking) {
    if (manual) drawUpdateUi()
    return
  }
  state.updateChecking = true
  drawUpdateUi()
  try {
    const info = await invoke<UpdateInfo>('check_update')
    if (!onUpdateChannel(info)) {
      state.updateInfo = undefined
      showCheckResult(t('Could not be checked.') + ' (' + updateChannel + ')', true, !state.updateCheckFeedback)
      return
    }
    state.updateInfo = info
    if (!state.dismissedVersion) {
      try { state.dismissedVersion = localStorage.getItem(laterKey) ?? '' } catch { /* session only */ }
    }
    // Make the startup result available in the menu without sending a
    // foreground notice. A manual click can join the same request.
    showCheckResult(info.updateAvailable
      ? t('VODKA {0} is available', info.latestVersion)
      : t("You're up to date"), false, !state.updateCheckFeedback)
  } catch (error) {
    showCheckResult(backendText(String(error)), true, !state.updateCheckFeedback)
  } finally {
    state.updateChecking = false
    state.updateCheckFeedback = false
    drawUpdateUi()
  }
}

function guardRepeat(event: KeyboardEvent): void {
  if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault()
}

function showUpdate(): void {
  if (state.boot?.platform?.updateMode === 'manual') return
  const info = state.updateInfo
  if (!info?.updateAvailable || state.updateChecking || updateBusy() || document.querySelector('dialog.version-picker')) return
  const dialog = document.createElement('dialog')
  dialog.className = 'version-picker'
  dialog.setAttribute('aria-labelledby', 'version-title')
  const selectedCore = state.config.paths.larpExe
  const size = info.assetSize ? ` · ${formatBytes(info.assetSize)}` : ''
  dialog.innerHTML = `
    <h2 id="version-title">${tx('VODKA {0} is available', info.latestVersion)}${esc(size)}</h2>
    <p>${tx('Installed v{0}', info.currentVersion)}</p>
    <p class="update-target">${tx('VODKA core')}: <bdi dir="ltr">${esc(selectedCore || t('Beside the launcher'))}</bdi></p>
    <p>${tx('VODKA will verify the download against the SHA-256 checksum from {0}.', 'GitHub · ' + updateChannel)}</p>
    <div class="release-notes" tabindex="0" dir="auto">${esc(info.notes.trim() || info.releaseName)}</div>
    <p>${tx('Your settings, saves and shader cache are kept.')}</p>
    <div class="version-actions">
      <button class="btn" type="button" autofocus>${tx('Cancel')}</button>
      <button class="btn primary" type="button">${tx('Update & Restart')}</button>
    </div>`
  const [cancel, next] = dialog.querySelectorAll('button')
  dialog.onkeydown = guardRepeat
  dialog.onclose = () => dialog.remove()
  cancel.onclick = () => dialog.close()
  next.onclick = event => {
    if (!dialog.open || event.detail > 1 || info.latestVersion !== state.updateInfo?.latestVersion) return
    dialog.close()
    void installUpdate('v' + info.latestVersion, selectedCore)
  }
  document.querySelector('#app')!.append(dialog)
  dialog.showModal()
}

// Lock the editable regions, keeping the progress banner and window buttons
// available. A picker opened before the lock may return even after a failed
// update. Its result belongs to the previous revision and must be discarded.
function setUpdateEditingLocked(locked: boolean): void {
  state.updateInstalling = locked
  if (locked) {
    state.updateRevision++
    state.cacheEdit = undefined
    const cache = el<HTMLInputElement>('path-cacheDir')
    if (cache) cache.value = cache.title = state.config.paths.cacheDir
    state.capturingBind = null
  }
  for (const region of document.querySelectorAll<HTMLElement>('.rail, .page-head, #pane, .actionbar, #palette-drawer')) {
    region.inert = locked
  }
}

function updateLocksClose(): boolean {
  return state.updateInstalling && (state.updateProgress?.stage === 'installing' || state.updateProgress?.stage === 'restarting')
}

// Fetch only on request. Keep the selected tag local to this dialog, separate
// from the latest-version banner and any in-flight startup update check.
async function showPreviousVersions(): Promise<void> {
  if (state.boot?.platform?.updateMode === 'manual') return
  if (updateBusy() || document.querySelector('dialog.version-picker')) return
  const dialog = document.createElement('dialog')
  dialog.className = 'version-picker'
  dialog.setAttribute('aria-labelledby', 'version-title')
  dialog.innerHTML = `
    <h2 id="version-title">${tx('Previous versions')}</h2>
    <p role="status" class="update-target">${tx('Loading versions…')}</p>
    <div class="select-wrap" hidden>
      <select class="select-native" aria-label="${tx('Choose a version')}"></select>
      <span class="select-chevron">${icons.chevron}</span>
    </div>
    <div class="version-actions">
      <button class="btn" type="button" autofocus>${tx('Cancel')}</button>
      <button class="btn primary" type="button" hidden disabled>${tx('Roll back')}</button>
    </div>`
  const title = dialog.querySelector('h2')!
  const status = dialog.querySelector('p')!
  const picker = dialog.querySelector('select')!
  const [cancel, next] = dialog.querySelectorAll('button')
  dialog.onkeydown = guardRepeat
  cancel.onclick = () => dialog.close()
  dialog.onclose = () => dialog.remove()
  document.querySelector('#app')!.append(dialog)
  dialog.showModal()
  try {
    const versions = await invoke<UpdateInfo[]>('previous_releases')
    if (!dialog.open) return
    if (!versions.every(onUpdateChannel)) {
      status.textContent = t('Could not be checked.') + ' (' + updateChannel + ')'
      return
    }
    if (!versions.length) {
      status.textContent = t('No older versions available.')
      return
    }
    status.textContent = t('Choose a version')
    picker.add(new Option(t('Choose a version'), '', true, true))
    for (const { latestVersion, assetSize } of versions) {
      const size = assetSize ? ' · ' + formatBytes(assetSize) : ''
      const option = new Option('v' + latestVersion + size, latestVersion)
      option.dir = 'ltr'
      picker.add(option)
    }
    picker.parentElement!.hidden = next.hidden = false
    picker.onchange = () => { next.disabled = !picker.value }
    picker.focus()
    next.onclick = () => {
      const version = picker.value
      if (!versions.some(v => v.latestVersion === version)) return
      const selectedCore = state.config.paths.larpExe
      title.textContent = t('Install VODKA v{0}?', version)
      status.textContent = t('This replaces VODKA and its launcher. Your game and saves stay in place. Older versions may ignore newer settings.')
        + (version === '0.8.0' ? '\n' + t('After rolling back to v0.8.0, you must install the next update manually from GitHub Releases.') : '')
        + '\n' + t('Updates') + ': ' + updateChannel + '\n' + t('VODKA core') + ': ' + (selectedCore || t('Beside the launcher'))
      picker.parentElement!.hidden = true
      next.textContent = t('Install and restart')
      cancel.focus()
      next.onclick = event => {
        // A double-click on Roll back must not approve the replacement.
        if (!dialog.open || event.detail > 1) return
        dialog.close()
        void installUpdate('v' + version, selectedCore)
      }
    }
  } catch {
    status.textContent = t('Could not load previous versions. Check your connection and try again.')
  }
}

async function installUpdate(version: string, selectedCore = state.config.paths.larpExe): Promise<void> {
  if (state.boot?.platform?.updateMode === 'manual') return
  if (state.updateInstalling) return
  if (state.modsBusy || state.setupBusy) {
    setNotice(t('Wait for the current task to finish before updating.'), true)
    return
  }
  if (isBusyProcess()) {
    setNotice(t('Stop VODKA before installing an update.'), true)
    return
  }
  if (state.runtimeBusy) {
    setNotice(t('Wait for runtime installation to finish before updating.'), true)
    return
  }
  setUpdateEditingLocked(true)
  state.updateProgress = { stage: 'checking', message: 'Starting update…', bytes: 0, total: null }
  views.updateChrome()
  try {
    await flushPendingWrites()
    // An edit started before the modal may have committed while it was
    // open. Never redirect a confirmed installation to a different core.
    if (selectedCore !== state.config.paths.larpExe) throw t('The core path changed. Review it and confirm again.')
    await invoke<UpdateInfo>('install_update', { larpExe: selectedCore, version })
  } catch (error) {
    setUpdateEditingLocked(false)
    state.updateProgress = undefined
    setNotice(error, true)
    views.updateChrome()
  }
}

export { checkForUpdates, dismissUpdate, drawUpdateUi, guardRepeat, showPreviousVersions, showUpdate, updateLocksClose, updateMenu }
