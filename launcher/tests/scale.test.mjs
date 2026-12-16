import assert from 'node:assert/strict'
import test from 'node:test'
import { runInNewContext } from 'node:vm'
import ts from 'typescript'
import { launcherScript, modules } from './launcher-source.mjs'

// Run the actual launcher handlers with WebView storage and zoom mocked at the boundary.
const scale = modules.find(file => file.fileName === 'scale.ts')
const code = launcherScript(scale.statements
  .filter(node => !ts.isImportDeclaration(node) && !ts.isExportDeclaration(node))
  .map(node => node.getText()).join('\n'))

function fixture(localStorage, size = () => ({ width: 1040, height: 700 })) {
  const calls = []
  const app = {
    localStorage, calls,
    getCurrentWindow: () => ({ innerSize: size, scaleFactor: () => 1 }),
    getCurrentWebview: () => ({ setZoom: zoom => calls.push(zoom) }),
    renderChoices: (_kind, _key, _title, value) => value,
  }
  runInNewContext(code, app)
  return app
}

const blocked = () => { throw Error('Storage disabled') }

test('a session choice, including reset, survives denied or read-only storage', async () => {
  for (const getItem of [blocked, () => '0.9']) {
    const app = fixture({ getItem, setItem: blocked })
    app.writeUiScale('1.3')
    await app.applyUiScale()
    assert.equal(app.readUiScale(), '1.3')
    assert.equal(app.renderUiScaleControl(), '1.3')
    app.writeUiScale('auto')
    await app.applyUiScale()
    assert.equal(app.renderUiScaleControl(), 'auto')
    assert.deepEqual(app.calls, [1.3, 1])
  }
})

test('valid choices persist across restarts; malformed sizes never reach zoom or storage', async () => {
  const saved = new Map([['vodka.uiScale', '3']])
  const localStorage = { getItem: key => saved.get(key), setItem: (key, value) => saved.set(key, value) }
  const app = fixture(localStorage)
  assert.equal(app.readUiScale(), 'auto')
  app.writeUiScale('1.15')
  app.writeUiScale('0')
  await app.applyUiScale()
  assert.deepEqual(app.calls, [1.15])
  assert.equal(fixture(localStorage).readUiScale(), '1.15')
})

test('late Auto size reads cannot supersede a manual selection or newer resize', async () => {
  let finish
  const stale = new Promise(resolve => { finish = resolve })
  let first = true
  const app = fixture({ getItem: blocked, setItem: blocked }, () => {
    if (first) { first = false; return stale }
    return { width: 1248, height: 840 }
  })
  const pending = app.applyUiScale()
  await app.applyUiScale()
  app.writeUiScale('0.9')
  await app.applyUiScale()
  finish({ width: 1560, height: 1050 })
  await pending
  assert.deepEqual(app.calls, [1.2, 0.9])
})
