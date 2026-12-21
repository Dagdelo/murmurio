// Run with node dashboard/tests/browser.cjs and playwright-core on NODE_PATH.
// Supply an absolute browser executable as the first argument to test another build.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const http = require('node:http')
const path = require('node:path')
const { chromium } = require('playwright-core')

const source = { id: 'mic', name: 'Microphone', kind: 'mic', language: 'en' }
const app = { id: 'app1', name: 'CHROME.EXE', kind: 'app', language: 'pt' }
const settings = { sources: [source, app], model: 'turbo', device: 'cuda', audio_days: 7, text_days: 30, lock_capture: false }
const now = Date.now()
function turn(id) {
  const s = id % 2 ? source : app
  const start_ms = now - (20001 - id) * 4000
  return {
    id: String(id), source: s.name, source_id: s.id, language: s.language, revision: 1, final_seq: id,
    text: id % 2 ? "I'll send the drawings this afternoon." : 'A entrega ficou para sexta.',
    audio: 'ready', start_ms, end_ms: start_ms + 3000,
  }
}
const rows = Array.from({ length: 20000 }, (_, i) => turn(i + 1))
const title = 'Projeto Azul <img src=x> — ' + 'anotações'.repeat(12)
rows.at(-3).tab = { kind: 'title', title }
rows.at(-3).words = [
  { text: 'A', start_ms: 0, end_ms: 130, probability: 0.812 },
  { text: ' entrega', start_ms: 150, end_ms: 640, probability: null },
]
rows.at(-5).tab = { kind: 'mixed' }
rows.at(-7).tab = { kind: 'unknown' }
rows.at(-9).tab = { kind: 'disabled' }
const state = {
  version: 1, status: 'listening', epoch: 'fixture', settings, available: settings.sources,
  glossary: { enabled: false, en: 0, pt: 0, whisper_en: 0, whisper_pt: 0 },
  active: ['mic'], retained_audio_days: 7,
  store: { audio_days: 1, generation: 'example', privacy: 1, new_count: 2, high_water: rows.length, used_bytes: 4e6,
    free_bytes: 18e9, pending_deletes: 0 },
  rows: rows.slice(-500), previews: [{ ...turn(20001), text: 'The last section…', final_seq: null }],
  backend: 'CUDA', adapter: 'Example adapter',
}
const streams = new Set()
const acks = []
const requests = []
let signedIn = true
let localTest = false
let initialRace = 'lock'
let signOuts = 0
let playbackWarning = false
let failMetrics = false
let delaySearch = false
let release
let ackFailed = false
let singlePart = false
let picked
let format = { timestamp: 'YYYY-MM-DD HH:mm:ss Z', aliases: {} }
let glossary = { enabled: false, en: [], pt: [] }
let holdGlossary
let rejectGlossary = false
let holdFormat
let holdPart
let playing = false
function silence() {
  const wav = Buffer.alloc(44 + 16000 * 2 * 3)
  wav.write('RIFF')
  wav.writeUInt32LE(wav.length - 8, 4)
  wav.write('WAVEfmt ', 8)
  wav.writeUInt32LE(16, 16)
  wav.writeUInt16LE(1, 20)
  wav.writeUInt16LE(1, 22)
  wav.writeUInt32LE(16000, 24)
  wav.writeUInt32LE(32000, 28)
  wav.writeUInt16LE(2, 32)
  wav.writeUInt16LE(16, 34)
  wav.write('data', 36)
  wav.writeUInt32LE(wav.length - 44, 40)
  return wav
}
const parts = ['Ada · Hello', 'João · Olá']
function publish(type = 'refresh') {
  for (const stream of streams) stream.write('data: ' + JSON.stringify({ type, privacy: state.store.privacy }) + '\n\n')
}
const assets = { '/': 'text/html', '/app.js': 'text/javascript', '/live.js': 'text/javascript', '/metrics.js': 'text/javascript', '/style.css': 'text/css' }

const server = http.createServer(async (req, res) => {
  if (Object.hasOwn(assets, req.url)) {
    res.writeHead(200, {
      'Content-Type': assets[req.url] + '; charset=utf-8',
      'Cache-Control': 'no-store',
      'Content-Security-Policy': "default-src 'self'; media-src blob:; worker-src 'none'; frame-ancestors 'none'",
    })
    const asset = fs.readFileSync(path.join(__dirname, '..', req.url === '/' ? 'index.html' : req.url), 'utf8')
    return res.end(localTest && req.url === '/' ? asset.replace('<body>', '<body data-local-test>') : asset)
  }
  if (!req.url.startsWith('/api/v1/')) return res.writeHead(404).end()
  const route = req.url.slice(7)
  const { privacy } = state.store
  const reply = (value, status = 200) => res.writeHead(status, { 'Content-Type': 'application/json' }).end(JSON.stringify(value))
  let text = ''
  for await (const chunk of req) text += chunk
  const body = text && JSON.parse(text)
  requests.push({ route, body: route === '/glossary' ? undefined : body })
  if (route === '/session' && req.method === 'POST') return reply({ token: 'fixture' })
  if (!signedIn || req.headers.authorization !== 'Bearer fixture') return reply({}, 401)
  if (route === '/session' && req.method === 'DELETE') {
    signOuts++
    return reply({})
  }
  if (route === '/events') {
    streams.add(res)
    res.on('close', () => streams.delete(res))
    res.writeHead(200, { 'Content-Type': 'text/event-stream' })
    res.write(': ready\n\n')
    res.write('data: ' + JSON.stringify({ type: 'refresh', privacy }) + '\n\n')
    return
  }
  if (route === '/state') {
    if (!initialRace) return reply(state)
    const stale = structuredClone(state)
    stale.rows = [{ ...turn(100), text: 'stale snapshot' }]
    if (initialRace === 'lock') signedIn = false
    else state.store.privacy++
    initialRace = null
    setTimeout(() => reply(stale), 50)
    return
  }
  if (route === '/control') {
    if (body.version !== state.version) return reply({ error: 'stale' }, 409)
    if (playbackWarning && body.action === 'resume' && !body.confirm_playback_stopped) {
      return reply({ error: 'playback_unconfirmed' }, 409)
    }
    state.active = body.action === 'pause' ? [] : ['mic']
    state.version++
    state.status = body.action === 'pause' ? 'paused' : 'listening'
    return reply(state)
  }
  if (route === '/settings') {
    assert.equal(state.status, 'paused')
    assert.equal(body.version, state.version)
    state.settings = body.settings
    if (body.settings.audio_days) state.retained_audio_days = body.settings.audio_days
    state.version++
    return reply(state)
  }
  if (route === '/history/search') {
    const start = body.page ?? 0
    const matches = rows.filter(t => (!body.query || t.text.includes(body.query)) &&
      (!body.tab || t.tab?.title?.includes(body.tab))).toReversed()
    if (delaySearch) await new Promise(resolve => { release = resolve })
    return reply({ rows: matches.slice(start, start + 100), next: start + 100 < matches.length ? start + 100 : null, privacy })
  }
  if (route === '/metrics/query') {
    if (failMetrics) return reply({}, 503)
    const bins = Array.from({ length: 12 }, (_, i) => ({
      metric: 'first_text', profile: state.settings.model + '_cuda', class: 'app', bin_minutes: body.bin_minutes,
      at_ms: body.from_ms + i * body.bin_minutes * 60000, count: 7, missing: 1,
      p50: 430, p95: 470 + i * 9, max: 620, latest: 380, estimated: false,
    }))
    return reply({ bins, privacy })
  }
  if (route === '/glossary') {
    if (req.method === 'GET' && holdGlossary) await holdGlossary
    if (state.status !== 'paused') return reply({}, 409)
    if (req.method === 'GET') return reply({ version: state.version, glossary })
    assert.equal(req.method, 'PUT')
    if (body.version !== state.version) return reply({}, 409)
    if (rejectGlossary) return reply({}, 400)
    glossary = body.glossary
    const { enabled, en, pt } = glossary
    const fits = terms => terms.filter((_, i) => Buffer.byteLength(terms.slice(0, i + 1).join(', ')) <= 200).length
    state.glossary = { enabled, en: en.length, pt: pt.length, whisper_en: fits(en), whisper_pt: fits(pt) }
    state.version++
    publish()
    if (holdGlossary) await holdGlossary
    return reply(state)
  }
  if (route === '/copy-format') {
    if (req.method === 'PUT') {
      if (JSON.stringify(body.previous) !== JSON.stringify(format)) return reply({}, 409)
      if (holdFormat) await holdFormat
      format = body.format
    }
    return reply(format)
  }
  if (route === '/copy' && body.scope === 'selected' && singlePart) {
    picked = body.selected.map(s => s.id)
    return reply({ id: 'picked', parts: 1, count: picked.length, start_ms: now - 5000, end_ms: now, privacy })
  }
  if (route === '/copy/picked/part') {
    if (holdPart) await holdPart
    return reply({ text: picked.join(', '), privacy })
  }
  if (route === '/copy/picked/ack') return reply({ complete: true, privacy })
  if (route === '/copy') return reply({
    id: 'job', parts: 2, count: 2, start_ms: now - 10000, end_ms: now, privacy,
    more: body.scope === 'all' && !body.from_seq, from_seq: body.from_seq ?? 1,
    through_seq: body.from_seq ? 4 : 2, high_water: 4,
  })
  if (route === '/copy/job/part') return reply({ text: parts[body.index], privacy })
  if (route === '/playback') {
    assert.equal(state.status, 'paused')
    playing = true
    return reply({ id: 'lease', privacy })
  }
  if (route.endsWith('/audio')) {
    assert.equal(req.headers['x-playback-id'], 'lease')
    assert.ok(playing)
    return res.writeHead(200, { 'Content-Type': 'audio/wav', 'X-Privacy': privacy }).end(silence())
  }
  if (route === '/playback/lease') {
    assert.equal(req.method, 'DELETE')
    playing = false
    return reply({})
  }
  if (route === '/copy/job/ack') {
    if (!ackFailed) {
      ackFailed = true
      return reply({}, 503)
    }
    acks.push(body.index)
    return reply({ complete: body.index === 1, privacy })
  }
  if (route === '/deletions/preview') return reply({ id: 'target', count: 1, clips: 1, sources: [source.name], start_ms: now - 10000, end_ms: now, privacy })
  return reply({}, 404)
})

async function test() {
  const executablePath = process.argv[2]
  const browser = await chromium.launch(executablePath ? { executablePath } : { channel: 'chrome' })
  try {
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    const page = await browser.newPage({ viewport: { width: 1280, height: 720 }, reducedMotion: 'reduce' })
    page.setDefaultTimeout(4500)
    const errors = []
    page.on('pageerror', e => { errors.push(e.message); console.error(e.message) })
    await page.addInitScript(() => {
      window.copies = []
      window.deny = true
      navigator.clipboard.writeText = async text => {
        if (window.deny) throw new Error('denied')
        window.copies.push(text)
      }
    })
    const snap = async name => {
      if (process.env.DASHBOARD_SHOTS) await page.screenshot({ path: path.join(process.env.DASHBOARD_SHOTS, name + '.png') })
    }
    const click = selector => page.locator(selector).click()
    const nav = name => click('[data-page=' + name + ']')
    const wait = selector => page.waitForSelector(selector)
    const layout = async () => assert.ok(await page.evaluate(() => document.body.scrollWidth <= innerWidth && document.querySelector('#control').getBoundingClientRect().bottom < innerHeight))
    await page.goto('http://127.0.0.1:' + server.address().port)
    await snap('pair')
    assert.match(await page.locator('#pairHint').innerText(), /Windows tray/)
    await page.evaluate(() => {
      window.stale = false
      new MutationObserver(entries => {
        for (const entry of entries) {
          for (const node of entry.addedNodes) if (node.textContent.includes('stale snapshot')) window.stale = true
        }
      }).observe(document.querySelector('#root'), { childList: true, subtree: true })
    })
    async function pair() {
      await page.locator('#code').focus()
      await page.keyboard.type('0123456789')
      await page.keyboard.press('Enter')
    }
    await pair()
    await wait('#issue:has-text("Access ended")')
    assert.equal(await page.evaluate(() => window.stale), false)
    signedIn = true
    initialRace = 'purge'
    await pair()
    await wait('#lines .preview')
    assert.equal(await page.evaluate(() => window.stale), false)
    await wait('#monitored li:first-child:has-text("Listening")')
    await wait('#monitored li:last-child:has-text("Waiting")')
    await wait('#retention:has-text("Speech clips · 1 day")')
    await wait('#retention:has-text("Saved window · 7 days")')
    await layout()
    await snap('live')
    await wait('#lines .source:has-text("Projeto Azul")')
    await wait('#lines .source:has-text("Multiple tabs")')
    await wait('#lines .source:has-text("Tab unknown")')
    assert.equal(await page.locator('#lines img').count(), 0)
    assert.equal(await page.locator('#lines input').count(), 500)
    assert.equal(await page.locator('#lines .preview input').count(), 0)
    const checks = page.locator('#lines input')
    await checks.nth(496).click()
    await checks.nth(499).click({ modifiers: ['Shift'] })
    assert.equal(await page.locator('#lines :checked').count(), 4)
    await page.keyboard.press('Control+c')
    await wait('#write:enabled')
    await page.keyboard.press('Enter')
    await wait('#feedback:has-text("blocked")')
    assert.equal(acks.length, 0)
    await page.evaluate(() => { window.deny = false })
    await click('#write')
    await wait('#write:has-text("Retry confirmation")')
    await click('#write')
    await wait('#write:has-text("2 of 2")')
    await click('#write')
    await wait('#message:has-text("Copied")')
    assert.deepEqual(acks, [0, 1])
    assert.deepEqual(await page.evaluate(() => window.copies), parts)
    const corrected = state.rows.at(-1)
    corrected.revision++
    corrected.text = 'Revisão da entrega.'
    state.store.mutation = 1
    publish()
    await wait('#lines small:has-text("Correction pending")')
    assert.equal(await page.locator('#lines').getByText('Revisão da entrega.').count(), 0)
    await click('#clearSelected')
    await wait('#lines .text:has-text("Revisão da entrega.")')
    singlePart = true
    const cells = page.locator('#lines tr:has(input) .text')
    const checked = () => page.locator('#lines :checked').evaluateAll(inputs => inputs.map(i => i.value))
    const copied = () => page.evaluate(() => window.copies.at(-1))
    await cells.nth(495).click()
    await wait('#message:has-text("Copied 1 line.")')
    assert.equal(await copied(), '19996')
    assert.equal(await page.isVisible('#clipboard'), false)
    assert.deepEqual(await checked(), ['19996'])
    await cells.nth(499).click({ modifiers: ['Control'] })
    assert.deepEqual(await checked(), ['19996', '20000'])
    await cells.nth(497).click({ modifiers: ['Shift'] })
    assert.deepEqual(await checked(), ['19998', '19999', '20000'])
    await cells.nth(498).click({ modifiers: ['Shift'] })
    assert.deepEqual(await checked(), ['19999', '20000'])
    await cells.nth(495).click({ modifiers: ['Control'] })
    await cells.nth(496).click({ modifiers: ['Control', 'Shift'] })
    assert.deepEqual(await checked(), ['19996', '19997', '19999', '20000'])
    await cells.nth(495).click({ modifiers: ['Control'] })
    assert.deepEqual(await checked(), ['19997', '19999', '20000'])
    assert.equal(await page.evaluate(() => window.copies.length), 3)
    await page.keyboard.press('Control+c')
    await wait('#message:has-text("Copied 3 lines.")')
    assert.deepEqual((await copied()).split(', ').sort(), ['19997', '19999', '20000'])
    await page.locator('#lines .preview .text').click()
    const box = await cells.nth(499).boundingBox()
    await page.mouse.move(box.x + 16, box.y + 22)
    await page.mouse.down()
    await page.mouse.move(box.x + 85, box.y + 22, { steps: 8 })
    await page.mouse.up()
    assert.ok(await page.evaluate(() => getSelection().toString().length))
    assert.equal(await page.evaluate(() => window.copies.length), 4)
    await page.evaluate(() => { getSelection().removeAllRanges(); window.deny = true })
    await cells.nth(499).click()
    await wait('#clipboard[open] #feedback:has-text("blocked")')
    assert.equal(await page.inputValue('#part'), '20000')
    await page.keyboard.press('Escape')
    await page.evaluate(() => { window.deny = false })
    await click('#clearSelected')
    let releasePart
    holdPart = new Promise(resolve => { releasePart = resolve })
    const delayed = page.waitForRequest(r => r.url().endsWith('/copy/picked/part'))
    await cells.nth(498).click()
    await delayed
    state.store.mutation++
    publish()
    await wait('#message:has-text("A transcript changed")')
    releasePart()
    holdPart = null
    assert.equal(await page.evaluate(() => window.copies.length), 4)
    assert.equal(await page.inputValue('#part'), '')
    holdPart = new Promise(resolve => { releasePart = resolve })
    const blocked = page.waitForRequest(r => r.url().endsWith('/copy/picked/part'))
    const cancelled = page.waitForEvent('requestfailed', r => r.url().endsWith('/copy/picked/part'))
    await cells.nth(497).click()
    await blocked
    await page.evaluate(() => document.dispatchEvent(new ClipboardEvent('copy')))
    await cancelled
    releasePart()
    holdPart = null
    assert.equal(await page.evaluate(() => window.copies.length), 4)
    await click('#clearSelected')
    await click('#latest')
    await click('#live .copyFormat')
    await wait('#format[open]')
    await page.selectOption('#aliasSource', 'app1')
    await page.fill('#alias', 'MY_ALIAS_HERE')
    await wait('#formatPreview:has-text("2026-12-21 14:06:31 -03:00 · MY_ALIAS_HERE ·")')
    await page.selectOption('#timestamp', 'HH:mm')
    assert.equal(await page.innerText('#formatPreview'), '14:06 · MY_ALIAS_HERE · See you tomorrow.')
    await page.selectOption('#aliasSource', 'mic')
    await page.fill('#alias', 'João')
    await page.selectOption('#timestamp', '')
    assert.equal(await page.innerText('#formatPreview'), 'João · See you tomorrow.')
    await page.selectOption('#timestamp', 'custom')
    await page.fill('#mask', 'invalid')
    assert.ok(await page.locator('#saveFormat').isDisabled())
    await page.fill('#mask', '[HH:mm:ss]')
    await page.selectOption('#aliasSource', 'app1')
    assert.equal(await page.inputValue('#alias'), 'MY_ALIAS_HERE')
    assert.equal(await page.innerText('#formatPreview'), '[14:06:31] · MY_ALIAS_HERE · See you tomorrow.')
    await snap('format')
    let releaseFormat
    holdFormat = new Promise(resolve => { releaseFormat = resolve })
    await click('#saveFormat')
    assert.ok(await page.locator('#copyPreferences').evaluate(form => form.inert))
    await page.keyboard.press('Escape')
    assert.ok(await page.isVisible('#format'))
    releaseFormat()
    holdFormat = null
    await wait('#message:has-text("Copy format saved.")')
    assert.deepEqual(format, { timestamp: '[HH:mm:ss]', aliases: { app1: 'MY_ALIAS_HERE', mic: 'João' } })
    assert.equal(state.status, 'listening')
    await click('#live .copyFormat')
    await wait('#format[open]')
    await page.selectOption('#aliasSource', 'app1')
    assert.equal(await page.inputValue('#mask'), '[HH:mm:ss]')
    await page.fill('#alias', '')
    await click('#saveFormat')
    await page.locator('#format').waitFor({ state: 'hidden' })
    assert.deepEqual(format.aliases, { mic: 'João' })
    await click('#live .copyFormat')
    await wait('#format[open]')
    format.aliases.app1 = 'Saved elsewhere'
    await click('#saveFormat')
    await wait('#formatError:has-text("another window")')
    await click('#cancelFormat')
    assert.equal(format.aliases.app1, 'Saved elsewhere')
    await click('#copyMore')
    await click('#copyAll')
    await wait('#summary:has-text("1 to 2 of 4")')
    await click('#write')
    await wait('#write:has-text("2 of 2")')
    await click('#write')
    await wait('#write:has-text("Preview next range")')
    await click('#write')
    await wait('#summary:has-text("3 to 4 of 4")')
    assert.equal(requests.findLast(r => r.route === '/copy').body.from_seq, 3)
    await page.keyboard.press('Escape')
    await nav('settings')
    await wait('#pauseHint')
    assert.ok(await page.isDisabled('#model'))
    assert.ok(await page.isDisabled('#editGlossary'))
    await wait('#glossarySummary:has-text("Pause capture to edit")')
    assert.ok(await page.locator('#nemotron:disabled').count())
    assert.equal(await page.locator('#preferences .primary').isDisabled(), true)
    assert.equal(await page.isChecked('#chrome_titles'), false)
    await click('#chrome_titles')
    await click('#available > div:nth-child(2) input')
    assert.equal(await page.isVisible('#chromeOption'), false)
    await click('#available > div:nth-child(2) input')
    assert.equal(await page.isChecked('#chrome_titles'), false)
    await click('#chrome_titles')
    await page.selectOption('#device', 'auto')
    await click('#control')
    await wait('#status:has-text("Paused")')
    await click('#preferences .primary')
    await wait('#effect:has-text("Automatic")')
    await wait('#effect:has-text("saved locally")')
    await wait('#effect:has-text("Mixed or uncertain")')
    await wait('#approve:has-text("Chrome titles")')
    assert.equal(requests.some(r => r.route === '/settings'), false)
    await click('#approve')
    await wait('#message:has-text("Settings saved")')
    assert.equal(state.settings.chrome_titles, true)
    await click('#control')
    await wait('#confirm[open]')
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel')
    await page.keyboard.press('Escape')
    assert.equal(await page.evaluate(() => document.activeElement.id), 'control')
    const approved = state.version
    playbackWarning = true
    await click('#control')
    await click('#approve')
    await wait('#prompt:has-text("Has playback stopped")')
    state.version++
    state.store.audio_days = 0
    publish()
    await wait('#retention:has-text("Audio suspended")')
    await click('#approve')
    await wait('#message:has-text("saved state changed")')
    assert.equal(requests.findLast(r => r.route === '/control').body.version, approved)
    assert.equal(state.status, 'paused')
    playbackWarning = false
    await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true })))
    assert.equal(await page.locator('#root > *').count(), 0)
    await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })))
    await wait('#lines .preview')
    assert.equal(signOuts, 0)
    await Promise.all([
      page.waitForResponse(r => r.url().endsWith('/session') && r.request().method() === 'DELETE'),
      page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: false }))),
    ])
    assert.equal(signOuts, 1)
    await pair()
    await wait('#lines .preview')
    await nav('history')
    await wait('#results button')
    await snap('history')
    const matches = page.locator('#results .text')
    await matches.nth(0).click()
    await wait('#message:has-text("Copied 1 line.")')
    assert.equal(await copied(), '20000')
    await matches.nth(2).click({ modifiers: ['Shift'] })
    assert.equal(await page.locator('#results :checked').count(), 3)
    await page.keyboard.press('Control+c')
    await wait('#message:has-text("Copied 3 lines.")')
    assert.equal(await copied(), '20000, 19999, 19998')
    await page.fill('#tab', 'Projeto Azul')
    await wait('#page:has-text("1 line")')
    assert.equal(await page.locator('#results :checked').count(), 0)
    assert.equal(await page.isVisible('#copyHistory'), false)
    assert.equal(await page.locator('#results tr').count(), 1)
    await click('#results button')
    await wait('#details:has-text("Projeto Azul")')
    assert.equal(await page.locator('#details img').count(), 0)
    assert.equal(await page.locator('#wordDetails').evaluate(el => el.open), false)
    await page.locator('#wordDetails summary').focus()
    await page.keyboard.press('Enter')
    await wait('#wordDetails p:has-text("uncalibrated")')
    assert.deepEqual(await page.locator('#wordRows tr:first-child td').allTextContents(), ['A', '0', '130', '0.812'])
    await wait('#wordRows td:has-text("Unknown")')
    await page.setViewportSize({ width: 640, height: 360 })
    assert.ok(await page.locator('#passage').evaluate(el => el.scrollWidth <= el.clientWidth))
    await page.setViewportSize({ width: 1280, height: 720 })
    await page.keyboard.press('Escape')
    await click('#filters button[type=reset]')
    await wait('#page:has-text("100 lines")')
    await click('#next')
    await wait('#page:has-text("Page 2")')
    await click('#results tr:first-child button')
    assert.equal(await page.isVisible('#wordDetails'), false)
    assert.equal(await page.locator('#wordRows tr').count(), 0)
    assert.equal(await page.locator('#details').getByText(/Projeto Azul/).count(), 0)
    await click('#play')
    await wait('audio[src]')
    assert.ok(playing)
    await Promise.all([page.waitForResponse(r => r.url().endsWith('/playback/lease')), click('#play')])
    assert.equal(playing, false)
    assert.equal(await page.locator('audio[src]').count(), 0)
    await click('#remove')
    await wait('#confirm[open]')
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel')
    await page.keyboard.press('Escape')
    await page.keyboard.press('Escape')
    await page.fill('#query', 'absent')
    await wait('#noResults:has-text("No matching")')
    await snap('empty')
    await nav('metrics')
    await wait('#graphs svg')
    await page.selectOption('#window', '15')
    await wait('#graphs small:has-text("1 min")')
    await snap('metrics')
    failMetrics = true
    await click('#interval button')
    await wait('#updated:has-text("failed")')
    const query = requests.findLast(item => item.route === '/metrics/query').body
    assert.equal(query.to_ms - query.from_ms, 900000)
    assert.equal(query.bin_minutes, 1)
    assert.equal(JSON.stringify(query).includes('Projeto Azul'), false)
    assert.equal(page.url().includes('Projeto'), false)
    assert.equal(await page.evaluate(() => new FormData(document.querySelector('#interval')).getAll('window').length), 1)
    await nav('settings')
    await snap('settings')
    assert.equal(await page.isChecked('#chrome_titles'), true)
    await click('#chrome_titles')
    await page.selectOption('#audio_days', '0')
    await click('#preferences .primary')
    await wait('#effect:has-text("Audio off")')
    await wait('#effect:has-text("Stop saving new Chrome titles")')
    await click('#approve')
    await wait('#retention:has-text("Audio off")')
    assert.equal(state.settings.chrome_titles, false)
    state.store.audio_days = 1
    publish()
    await wait('#retention:has-text("Existing clips · 1 day")')
    await wait('#retention:has-text("Saved window · 7 days")')
    await nav('settings')
    await page.selectOption('#audio_days', '1')
    await click('#preferences .primary')
    await wait('#effect:has-text("Shorter retention can permanently delete")')
    await page.keyboard.press('Escape')
    state.settings.sources[1].name = 'LocalMeeting'.repeat(15) + '.exe'
    publish()
    await wait('#monitored:has-text("LocalMeeting")')
    await page.setViewportSize({ width: 1920, height: 1080 })
    await layout()
    await page.setViewportSize({ width: 640, height: 360 })
    await page.emulateMedia({ forcedColors: 'active' })
    await layout()
    await nav('live')
    await layout()
    await snap('compact')
    await click('#monitorToggle')
    await wait('#monitor:popover-open')
    await page.keyboard.press('Escape')
    await page.emulateMedia({ forcedColors: 'none' })
    await page.setViewportSize({ width: 1280, height: 720 })
    await nav('history')
    delaySearch = true
    await page.fill('#query', 'entrega')
    for (let attempt = 0; !release && attempt < 40; attempt++) await page.waitForTimeout(50)
    assert.ok(release)
    delaySearch = false
    rows.length = 0
    state.store.privacy++
    state.rows = state.previews = []
    publish('purge')
    await wait('#noResults:has-text("No matching")')
    release()
    await page.waitForTimeout(100)
    assert.equal(await page.locator('#root').getByText(/entrega/).count(), 0)
    state.rows = [{ ...turn(20002), tab: { kind: 'title', title } }]
    publish()
    await nav('live')
    await wait('#lines .source:has-text("Projeto Azul")')
    await click('#copyNew')
    await wait('#write:enabled')
    signedIn = false
    publish()
    await wait('#issue:has-text("Access ended")')
    assert.equal(await page.locator('#root > *').count(), 0)
    assert.equal(await page.locator('textarea').count(), 0)
    assert.equal(await page.locator('body').getByText(/Projeto Azul/).count(), 0)
    await snap('lock')
    signedIn = true
    state.status = 'paused'
    localTest = true
    await page.reload()
    await wait('#pairHint:has-text("MurmurIO Test terminal")')
    assert.doesNotMatch(await page.locator('#gate').innerText(), /tray/i)
    await pair()
    await wait('#status:has-text("Paused")')
    await nav('settings')
    assert.ok(await page.locator('#lock_capture').isDisabled())
    await click('#control')
    await wait('#confirm[open]')
    assert.match(await page.locator('#confirm').innerText(), /Closing this dashboard also ends the test/)
    await page.keyboard.press('Escape')

    const model = page.getByRole('combobox', { name: 'Model', exact: true })
    await model.press('End')
    assert.equal(await model.inputValue(), 'small')
    await click('#reset')
    assert.equal(await model.inputValue(), 'turbo')
    state.nemotron = true
    state.backend = state.adapter = null
    publish()
    await wait('#model:has(#nemotron:enabled)')
    assert.equal(await model.inputValue(), 'turbo')
    await page.locator('#discover').press('Tab')
    await wait('#model:focus-visible')
    await page.keyboard.press('End')
    assert.equal(await model.inputValue(), 'nemotron')
    assert.equal(await page.inputValue('#device'), 'cuda')
    assert.ok(await page.isDisabled('#device'))
    assert.ok(await page.isDisabled('#control'))
    await wait('#modelHint:has-text("Experimental")')
    await layout()
    await snap('nemotron')
    await model.press('Home')
    assert.equal(await page.inputValue('#device'), 'auto')
    assert.ok(await page.isEnabled('#device'))
    await model.press('End')
    await click('#preferences .primary')
    await wait('#effect:has-text("Nemotron 3.5 Streaming 0.6B (Q8) · CUDA")')
    state.nemotron = false
    publish()
    await wait('#modelHint:has-text("Nemotron is unavailable")')
    await click('#approve')
    await wait('#message:has-text("Whisper")')
    assert.equal(state.settings.model, 'turbo')
    assert.ok(await page.isDisabled('#preferences .primary'))
    state.nemotron = true
    publish()
    await click('#preferences .primary')
    await click('#approve')
    await wait('#message:has-text("Settings saved")')
    await wait('#engine:has-text("Nemotron")')
    assert.equal(state.settings.model, 'nemotron')
    assert.equal(state.settings.device, 'cuda')
    assert.deepEqual(state.settings.sources.map(s => s.language), ['en', 'pt'])
    assert.equal(state.status, 'paused')

    await nav('settings')
    await model.press('Home')
    assert.ok(!requests.some(r => r.route === '/glossary'))
    const edit = page.locator('#editGlossary')
    const openGlossary = async () => {
      await edit.press('Enter')
      await wait('#glossaryEnabled:focus')
    }
    let releaseGlossary
    holdGlossary = new Promise(resolve => { releaseGlossary = resolve })
    const loading = page.waitForRequest(r => r.url().endsWith('/glossary'))
    await edit.press('Enter')
    await loading
    await wait('#glossaryStatus:has-text("Loading")')
    assert.ok(await page.isDisabled('#saveGlossary'))
    await page.keyboard.press('Escape')
    await wait('#editGlossary:focus')
    releaseGlossary()
    holdGlossary = null
    await openGlossary()
    assert.ok(!await page.isChecked('#glossaryEnabled'))
    await snap('glossary-empty')
    await page.keyboard.press('Space')
    await wait('#glossaryStatus:has-text("Add a term")')
    assert.ok(await page.isDisabled('#saveGlossary'))
    await page.keyboard.press('Tab')
    await wait('#glossaryEn:focus-visible')
    for (const invalid of ['...', 'one\ttwo', 'a\u202eb', 'a\u2028b', 'a'.repeat(81), '語'.repeat(67),
      Array.from({ length: 101 }, (_, i) => i).join('\n'),
      Array.from({ length: 70 }, (_, i) => i + 'é'.repeat(70)).join('\n')]) {
      await page.fill('#glossaryEn', invalid)
      assert.ok(await page.isDisabled('#saveGlossary'))
      assert.equal(await page.getAttribute('#glossaryEn', 'aria-invalid'), 'true')
    }
    await page.fill('#glossaryEn', '𐐀'.repeat(40) + 'a'.repeat(40))
    assert.ok(await page.isEnabled('#saveGlossary'))
    await page.fill('#glossaryEn', 'FluxNote SDK\nC++\nWindows Audio Session API')
    await page.fill('#glossaryPt', '  Sa\u0303o Paulo \n\nSÃO PAULO\nCentro de Cópias')
    await wait('#countPt:has-text("2 of 100")')
    await snap('glossary')
    const terms = ['á'.repeat(60), 'b'.repeat(78), 'FluxNote SDK']
    await page.fill('#glossaryEn', terms.join('\n') + '\nfluxnote sdk')
    await wait('#countEn:has-text("3 of 100 · Whisper fits 2")')
    rejectGlossary = true
    await click('#saveGlossary')
    await wait('#glossaryStatus:has-text("Check the phrases")')
    rejectGlossary = false
    holdGlossary = new Promise(resolve => { releaseGlossary = resolve })
    await click('#saveGlossary')
    await wait('#glossarySummary:has-text("On · English 3 (Whisper fits 2)")')
    await wait('#glossaryStatus:has-text("Saving")')
    await page.keyboard.press('Escape')
    assert.ok(await page.isVisible('#glossary'))
    releaseGlossary()
    holdGlossary = null
    await wait('#editGlossary:focus')
    assert.deepEqual(glossary, { enabled: true, en: terms, pt: ['São Paulo', 'Centro de Cópias'] })
    assert.equal(await page.inputValue('#glossaryEn'), '')
    assert.equal(await page.inputValue('#glossaryPt'), '')
    assert.equal(await model.inputValue(), 'turbo')
    assert.equal(state.settings.model, 'nemotron')
    assert.equal(state.status, 'paused')

    await openGlossary()
    assert.equal(await page.inputValue('#glossaryEn'), terms.join('\n'))
    await page.uncheck('#glossaryEnabled')
    await click('#saveGlossary')
    await wait('#glossarySummary:has-text("Off · English 3")')
    assert.deepEqual(glossary.en, terms)
    await openGlossary()
    await page.fill('#glossaryPt', 'Draft term')
    state.version++
    await click('#saveGlossary')
    await wait('#glossaryStatus:has-text("Close and reopen")')
    assert.ok(await page.isDisabled('#saveGlossary'))
    assert.equal(await page.inputValue('#glossaryPt'), 'Draft term')
    await click('#cancelGlossary')
    await openGlossary()
    assert.equal(await page.inputValue('#glossaryPt'), 'São Paulo\nCentro de Cópias')
    await page.fill('#glossaryEn', '')
    await page.fill('#glossaryPt', '')
    await click('#saveGlossary')
    await wait('#glossarySummary:has-text("Off · Add names")')
    assert.deepEqual(glossary, { enabled: false, en: [], pt: [] })
    await openGlossary()
    await page.fill('#glossaryEn', 'Private draft')
    assert.equal(await page.evaluate(() => {
      const field = document.querySelector('#glossaryEn')
      window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }))
      return field.value
    }), '')
    await page.evaluate(() => window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true })))
    await wait('#editGlossary:enabled')
    assert.ok(!await page.isVisible('#glossary'))
    await openGlossary()
    state.status = 'listening'
    state.version++
    publish()
    await wait('#glossaryStatus:has-text("Capture or settings changed")')
    assert.ok(await page.isDisabled('#saveGlossary'))
    assert.ok(!await page.isEditable('#glossaryPt'))
    await page.keyboard.press('Escape')
    await click('#control')
    await wait('#editGlossary:enabled')
    failMetrics = false
    await nav('metrics')
    await wait('#graphs h2:has-text("NEMOTRON CUDA")')

    state.status = 'fault'
    state.reason = 'Model or backend unavailable.'
    publish()
    await wait('#reason:has-text("Pause capture")')
    await nav('settings')
    assert.ok(await model.isDisabled())
    await click('#control')
    await wait('#model:enabled')
    state.reason = null
    await click('#control')
    await wait('#effect:has-text("Nemotron")')
    state.nemotron = false
    publish()
    await wait('#control:has-text("Choose model")')
    await click('#approve')
    await wait('#message:has-text("Whisper")')
    assert.equal(requests.findLast(r => r.route === '/control').body.action, 'pause')
    await page.reload()
    await pair()
    await wait('#control:has-text("Choose model")')
    await wait('#engine:has-text("Nemotron")')
    await page.setViewportSize({ width: 640, height: 360 })
    await page.emulateMedia({ forcedColors: 'active' })
    await page.locator('#control').press('Enter')
    await wait('#model:focus-visible')
    assert.equal(await model.inputValue(), 'nemotron')
    assert.ok(await page.locator('#nemotron:disabled').count())
    assert.ok(await page.isDisabled('#preferences .primary'))
    await layout()
    await snap('nemotron-missing')
    await model.press('Home')
    assert.equal(await model.inputValue(), 'turbo')
    assert.ok(await page.isEnabled('#device'))
    assert.equal(await page.inputValue('#device'), 'cuda')
    await click('#preferences .primary')
    await wait('#effect:has-text("Whisper Large v3 Turbo")')
    await click('#approve')
    await wait('#control:has-text("Start capture")')
    assert.equal(state.settings.model, 'turbo')
    assert.equal(state.status, 'paused')
    await nav('settings')
    await openGlossary()
    assert.ok(await page.locator('#glossary').evaluate(el => el.scrollWidth <= el.clientWidth))
    await snap('glossary-compact')
    await page.fill('#glossaryPt', 'Private draft')
    signedIn = false
    await click('#saveGlossary')
    await wait('#issue:has-text("Access ended")')
    assert.equal(await page.locator('#glossary').count(), 0)
    assert.doesNotMatch(JSON.stringify(requests), /Private draft|FluxNote|Centro de Cópias/)
    assert.deepEqual(errors, [])
    console.log('Dashboard fixture passed in ' + browser.version())
  } finally {
    await browser.close()
    server.closeAllConnections()
    server.close()
  }
}
test().catch(error => { console.error(error); process.exitCode = 1 })
