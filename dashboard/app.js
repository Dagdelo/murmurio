import { $, transcripts, element, icon, language, selection, stamp, tabLabel } from './live.js'
import { metrics } from './metrics.js'

const base = '/api/v1'
const localTest = document.body.hasAttribute('data-local-test')
const newCode = localTest ? 'Press Enter in the MurmurIO Test terminal for a new code.' : 'Get a fresh code from the tray.'
const offline = 'Disconnected · capture status unknown. ' + (localTest ?
  'Type Q and press Enter in the MurmurIO Test terminal to quit.' : 'Use Stop in the Windows tray to stop recording.')
if (localTest) {
  $('#pairHint').textContent = 'Use Alt + Tab to find the MurmurIO Test terminal. Press Enter there and type the latest 10-digit code here within 60 seconds.'
}
let token
let session
let page = 'live'

for (let x = 0; x < 480; x += 6) {
  const line = document.createElementNS('http://www.w3.org/2000/svg', 'path')
  const height = 2 + (1 + Math.cos(x / 36)) * (11 + 9 * Math.cos(x / 8)) * Math.abs(Math.sin(x / 120))
  line.setAttribute('d', 'M' + x + ' ' + (55 - height) + 'v' + 2 * height)
  line.setAttribute('opacity', .4 + height / 65)
  $('#art').append(line)
}

function lockNotice(settings) {
  if (localTest) return 'The test ends when Windows locks.'
  return settings.lock_capture ? 'Continue on lock.' : 'Pause on lock.'
}

function glossaryTerms(text) {
  const unique = new Map()
  const encoder = new TextEncoder()
  let bytes = 0
  let whisper = 0
  for (const [i, line] of text.split('\n').entries()) {
    const term = line.trim().normalize('NFC')
    if (!term) continue
    const length = encoder.encode(term).length
    if (length > 200 || [...term].length > 80) return { error: 'Shorten line ' + (i + 1) + ' to 80 characters and 200 UTF-8 bytes or fewer.' }
    if (!/[\p{Alphabetic}\p{N}]/u.test(term) || /[\p{Cc}\p{Cs}\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/u.test(term)) {
      return { error: 'Line ' + (i + 1) + ' needs a letter or number and no control or direction marks.' }
    }
    const key = term.toLowerCase()
    if (unique.has(key)) continue
    unique.set(key, term)
    bytes += length
    if (unique.size > 100 || bytes > 8192) return { error: 'Use up to 100 distinct phrases and 8,192 UTF-8 bytes.' }
    if (bytes + 2 * (unique.size - 1) <= 200) whisper = unique.size
  }
  return { terms: [...unique.values()], whisper }
}

function clear(message = '', signOut = false) {
  session?.abort()
  session = null
  if (signOut) {
    token = undefined
    page = 'live'
  }
  getSelection().removeAllRanges()
  $('#root').replaceChildren()
  $('#gate').hidden = false
  $('#issue').textContent = message
  $('#code').value = ''
  $('#pair').hidden = !!token
  $('#pair button').disabled = false
  $('#reconnect').hidden = !token
  document.title = 'Pair dashboard · MurmurIO'
  if (!document.hidden) $(token ? '#reconnect' : '#code').focus()
}

function restore() {
  if (document.hidden || session || !token) return
  connect()
}

document.addEventListener('visibilitychange', () => document.hidden ? clear() : restore())
document.addEventListener('freeze', () => clear())
window.addEventListener('pagehide', event => {
  if (event.persisted) clear()
  else signOut()
})

function signOut() {
  if (token) fetch(base + '/session', {
    method: 'DELETE', headers: { Authorization: 'Bearer ' + token }, keepalive: true, credentials: 'omit', redirect: 'error',
  }).catch(() => {})
  clear('Signed out of this tab. Capture settings are unchanged.', true)
}
window.addEventListener('pageshow', restore)
$('#pair').onsubmit = e => { e.preventDefault(); connect($('#code').value) }
$('#reconnect').onclick = restore

async function connect(code) {
  if (session || document.hidden) return
  session = new AbortController()
  const { signal } = session
  const cancelled = () => { throw new DOMException('Cancelled', 'AbortError') }
  let state
  let dashboard
  let charts
  let updateGlossary
  let updating = false
  let dirty = false
  let busy = false
  let refreshTimer
  let heartbeat
  let savedVersion
  let whisperDevice
  const missingModel = model => model === 'nemotron' && state.nemotron !== true
  const unavailable = 'Nemotron is unavailable. Choose Whisper in Settings or reopen MurmurIO Test to retry.'
  const headers = () => token ? { Authorization: 'Bearer ' + token } : {}
  const active = () => !signal.aborted && !document.hidden

  function invalidate() {
    if (!active()) return
    clear()
    connect()
  }

  function checkPrivacy(privacy) {
    if (!active()) cancelled()
    if (state && privacy !== state.store.privacy) {
      invalidate()
      cancelled()
    }
  }

  async function api(path, body, options = {}) {
    if (!active()) cancelled()
    const request = AbortSignal.any([signal, AbortSignal.timeout(20000), ...(options.signal ? [options.signal] : [])])
    const response = await fetch(base + path, {
      method: options.method ?? (body ? 'POST' : 'GET'), signal: request, redirect: 'error',
      headers: { ...headers(), ...(body && { 'Content-Type': 'application/json' }), ...options.headers },
      body: JSON.stringify(body), cache: 'no-store', credentials: 'omit',
    })
    request.throwIfAborted()
    if (response.status === 401 && token) {
      clear('Access ended. ' + newCode, true)
      cancelled()
    }
    const wav = options.audio && response.ok
    const data = wav ? await response.blob() : await response.json().catch(() => ({}))
    request.throwIfAborted()
    if (!response.ok) throw Object.assign(new Error('Request failed'), { status: response.status, reason: data.error })
    if (wav) checkPrivacy(Number(response.headers.get('X-Privacy') ?? NaN))
    else if (data.store || data.privacy != null) checkPrivacy(data.store?.privacy ?? data.privacy)
    return data
  }

  function notice(text) {
    const target = $('dialog[open] #feedback') ?? $('dialog[open] #availability') ?? $('#message')
    target.textContent = text
  }

  function run(task) {
    if (!active()) return
    task().catch(error => {
      if (!active() || error.name === 'AbortError') return
      if (error.status === 409) {
        refresh()
        notice(error.reason === 'playback_active' ? 'Stop playback in the other tab before resuming.' :
          'The saved state changed. Check the latest settings or clear your selection and try again.')
      } else notice(error.status === 413 ? 'Too many lines. Choose a shorter range in History.' :
        'Request failed. Check the service and try again.')
    })
  }

  function show(name) {
    const previous = page
    page = name
    for (const panel of document.querySelectorAll('#content > section')) panel.hidden = panel.id !== name
    for (const button of document.querySelectorAll('nav button')) {
      if (button.dataset.page === name) button.setAttribute('aria-current', 'page')
      else button.removeAttribute('aria-current')
    }
    document.title = $('#' + page + ' h1').textContent + ' · MurmurIO'
    $('#message').textContent = ''
    const heading = $('#' + page + ' h1')
    heading.tabIndex = -1
    heading.focus({ preventScroll: true })
    window.scrollTo(0, 0)
    if (page === 'history') dashboard.search()
    if (page === 'live') dashboard.draw()
    if (page === 'settings' && (previous !== page || savedVersion == null)) loadSettings()
    else if (previous === 'settings') updateModel()
    charts.visible(page === 'metrics')
  }

  function updateModel() {
    const { settings, status } = state
    const paused = status === 'paused'
    const model = $('#model')
    const nemo = model.value === 'nemotron'
    const missing = missingModel(model.value)
    $('#nemotron').disabled = state.nemotron !== true
    $('#nemotron').hidden = state.nemotron !== true && !nemo && settings.model !== 'nemotron'
    model.disabled = !paused
    $('#device').disabled = nemo
    const hint = $('#modelHint')
    const text = !nemo ? '' : missing ? unavailable :
      'Experimental · CUDA only. Per-word scores are unavailable. To switch back, pause capture and choose Whisper.'
    hint.hidden = !nemo
    if (hint.textContent !== text) hint.textContent = text
    $('#pauseHint').hidden = paused
    $('#preferences .primary').disabled = !paused || missing

    const pending = page === 'settings' && model.value !== settings.model
    const ctl = $('#control')
    ctl.disabled = busy || status === 'stopping' || (paused && pending)
    ctl.textContent = !paused ? (status === 'stopping' ? 'Stopping…' : 'Pause capture') :
      pending ? 'Save model first' : missingModel(settings.model) ? 'Choose model' :
      settings.sources.length ? 'Start capture' : 'Choose sources'
  }

  function render(next) {
    if (!active() || next.version < state.version) return
    if (state.epoch !== next.epoch || state.store.generation !== next.store.generation) {
      clear('The service restarted. Pair again.', true)
      return
    }
    if (next.store.mutation !== state.store.mutation && copying && !copying.signal.aborted) {
      copying.abort()
      $('#clipboard').close()
      notice('A transcript changed. Prepare a fresh copy to include the correction.')
    }
    // Pausing or saving a glossary leaves an open settings draft valid.
    if (savedVersion === state.version && state.retained_audio_days === next.retained_audio_days &&
        JSON.stringify(state.settings) === JSON.stringify(next.settings)) savedVersion = next.version
    state = next
    const { settings, available, status, reason, store, backend, adapter } = state
    const label = status[0].toUpperCase() + status.slice(1)
    if ($('#status').dataset.state !== status) {
      $('#status').textContent = label
      $('#status').dataset.state = status
    }
    updateModel()
    updateGlossary()
    const recovery = missingModel(settings.model) ? unavailable : settings.model === 'nemotron' && status === 'fault' ?
      'Pause capture, then choose a Whisper model in Settings.' : ''
    $('#reason').textContent = [reason, recovery, store.pressure ? 'Storage space is low.' : ''].filter(Boolean).join('\n')
    const sources = settings.sources.map(s => {
      const item = element('li')
      const ready = available.some(a => a.id === s.id)
      const sourceStatus = state.active.includes(s.id) ? label : !ready ? 'Unavailable' :
        status === 'listening' ? 'Waiting' : label
      item.append(icon(s.kind), s.name, element('small', language(s.language) + ' · ' + sourceStatus))
      return item
    })
    $('#monitored').replaceChildren(...(sources.length ? sources : ['No sources selected']))
    $('#engine').textContent = [$('#model option[value="' + settings.model + '"]').text,
      backend ? [backend.toUpperCase(), adapter].filter(Boolean).join(' · ') : settings.device.toUpperCase() + ' requested'].join('\n')
    $('#retention').textContent = effectiveRetention()
    $('#storage').textContent = (store.used_bytes / 1048576).toFixed(1) + ' MiB used · ' +
      (store.free_bytes / 1073741824).toFixed(1) + ' GiB free · ' + store.pending_deletes + ' pending deletions'
    dashboard.update(state)
  }

  async function refresh() {
    dirty = true
    if (updating || !active()) return
    updating = true
    try {
      while (dirty && active()) {
        dirty = false
        render(await api('/state'))
      }
    } catch {
      if (active()) clear(offline)
    } finally { updating = false }
  }

  async function events() {
    const watchdog = () => {
      clearTimeout(heartbeat)
      heartbeat = setTimeout(() => clear(offline), 30000)
    }
    watchdog()
    const response = await fetch(base + '/events', { headers: headers(), cache: 'no-store', credentials: 'omit', redirect: 'error', signal })
    signal.throwIfAborted()
    if (response.status === 401) return clear('Access ended. Pair again.', true)
    if (!response.ok) return clear(offline)
    let buffer = ''
    for await (const text of response.body.pipeThrough(new TextDecoderStream())) {
      signal.throwIfAborted()
      watchdog()
      buffer += text
      const messages = buffer.split(/\r?\n\r?\n/)
      buffer = messages.pop()
      for (const message of messages) {
        const data = message.split(/\r?\n/).filter(s => s.startsWith('data:')).map(s => s.slice(5)).join('\n')
        if (!data) continue
        const event = JSON.parse(data)
        if (event.privacy !== state.store.privacy || event.type !== 'refresh') return invalidate()
        if (!dashboard && active()) mount()
        if (!refreshTimer) refreshTimer = setTimeout(() => { refreshTimer = null; refresh() }, 25)
      }
    }
    if (active()) clear(offline)
  }

  function ask(prompt, effect, action, danger = false) {
    const dialog = $('#confirm')
    $('#prompt').textContent = prompt
    $('#effect').textContent = effect
    $('#approve').textContent = action
    $('#approve').className = danger ? 'danger' : 'primary'
    dialog.returnValue = ''
    dialog.showModal()
    return new Promise(resolve => {
      dialog.onclose = () => resolve(active() && dialog.returnValue === 'yes')
    })
  }

  const retention = s => (s.audio_days ? 'Speech clips · ' + days(s.audio_days) : 'Audio off') + '\nText · ' + days(s.text_days)
  const days = n => n + (n === 1 ? ' day' : ' days')
  const scope = s => s.sources.map(a => a.name + ' (' + language(a.language) + ')').join(', ') || 'No sources'
  function effectiveRetention() {
    const { settings, store, retained_audio_days } = state
    const saved = 'Saved window · ' + days(retained_audio_days)
    let audio = settings.audio_days ? 'Speech clips · ' + days(store.audio_days) : 'Audio off'
    if (settings.audio_days && !store.audio_days) audio = 'Audio suspended · low storage'
    if (store.audio_days && store.audio_days !== retained_audio_days) {
      audio += settings.audio_days ? ' (storage limit)' : '\nExisting clips · ' + days(store.audio_days) + ' (storage limit)'
    }
    if (!settings.audio_days || store.audio_days !== retained_audio_days) audio += '\n' + saved
    return audio + '\nText · ' + days(settings.text_days)
  }

  async function control(action, version = state.version, confirm = false) {
    if (action === 'resume' && missingModel(state.settings.model)) return notice(unavailable)
    busy = true
    $('#control').disabled = true
    try {
      const next = await api('/control', { action, version, ...(confirm && { confirm_playback_stopped: true }) })
      render(next)
    } catch (error) {
      if (error.reason !== 'playback_unconfirmed' || confirm) throw error
      if (await ask('Has playback stopped?', 'An earlier player lost contact. Check every tab and stop all clips first.', 'Playback stopped, resume')) {
        await control('resume', version, true)
      }
    } finally {
      busy = false
      if (active()) updateModel()
    }
  }

  function readSources() {
    return Array.from($('#available').children)
      .filter(row => row.querySelector('input').checked)
      .map(row => ({ ...row.source, language: row.querySelector('select').value }))
  }

  function updateChromeOption() {
    const enabled = readSources().some(s => s.kind === 'app' && s.name.toLowerCase() === 'chrome.exe')
    $('#chromeOption').hidden = !enabled
    if (!enabled) $('#chrome_titles').checked = false
  }

  function listSources(sources, chosen) {
    const all = new Map([...chosen, ...sources].map(source => [source.id, source]))
    const list = Array.from(all.values(), source => {
      const row = element('div')
      row.source = source
      const label = element('label')
      const check = element('input')
      check.type = 'checkbox'
      const saved = chosen.find(s => s.id === source.id)
      check.checked = !!saved
      const missing = !sources.some(s => s.id === source.id)
      label.append(check, icon(source.kind), source.name + (missing ? ' · unavailable' : ''))
      const locale = element('select')
      locale.setAttribute('aria-label', 'Language for ' + source.name)
      locale.append(new Option('English', 'en'), new Option('Portuguese', 'pt'))
      locale.value = (saved ?? source).language
      locale.disabled = !saved
      check.onchange = () => {
        locale.disabled = !check.checked
        updateChromeOption()
      }
      row.append(label, locale)
      return row
    })
    $('#available').replaceChildren(...(list.length ? list : ['No inputs found. Connect a microphone or play audio in an app, then refresh sources.']))
    updateChromeOption()
  }

  function loadSettings() {
    savedVersion = state.version
    for (const key of ['model', 'device', 'audio_days', 'text_days']) $('#' + key).value = state.settings[key]
    whisperDevice = state.settings.device
    updateModel()
    $('#lock_capture').checked = state.settings.lock_capture
    $('#chrome_titles').checked = state.settings.chrome_titles === true
    listSources(state.available, state.settings.sources)
  }

  async function save() {
    if (state.status !== 'paused') return notice('Pause capture before saving settings.')
    const settings = {
      sources: readSources(), model: $('#model').value, device: $('#device').value,
      audio_days: Number($('#audio_days').value), text_days: Number($('#text_days').value),
      lock_capture: $('#lock_capture').checked, chrome_titles: $('#chrome_titles').checked,
    }
    if (settings.sources.filter(s => s.kind === 'app').length > 8) {
      notice('Select up to eight apps plus the microphone.')
      return
    }
    const current = state.settings
    const shorter = settings.text_days < current.text_days ||
      (settings.audio_days && settings.audio_days < state.retained_audio_days)
    const effect = 'Current sources\n' + scope(current) + '\n\nNew sources\n' + scope(settings) +
      '\n\n' + $('#model').selectedOptions[0].text + ' · ' + $('#device').selectedOptions[0].text +
      '\nCurrent audio window · ' + days(state.retained_audio_days) + '\n' + retention(settings) + '\n' + lockNotice(settings) +
      (settings.chrome_titles ? '\n\n' + $('#titleHint').textContent :
        current.chrome_titles ? '\n\nStop saving new Chrome titles. Existing titles remain in History.' : '') +
      (shorter ? '\n\nShorter retention can permanently delete older records.' : '')
    const saveLabel = settings.chrome_titles && !current.chrome_titles ? 'Save settings and Chrome titles' : 'Save settings'
    if (!await ask('Save settings?', effect, saveLabel, !!shorter)) return
    if (state.status !== 'paused') return notice('Pause capture before saving settings.')
    if (missingModel(settings.model)) return notice(unavailable)
    render(await api('/settings', { settings, version: savedVersion }, { method: 'PUT' }))
    if (!active()) return
    loadSettings()
    show('live')
    notice('Settings saved.')
  }

  function glossaryEditor() {
    const edit = $('#editGlossary')
    const dialog = $('#glossary')
    const form = $('#glossaryForm')
    const fields = $('#glossaryFields')
    const enabled = $('#glossaryEnabled')
    const status = $('#glossaryStatus')
    const submit = $('#saveGlossary')
    const cancel = $('#cancelGlossary')
    const lists = [['en', $('#glossaryEn'), $('#countEn')], ['pt', $('#glossaryPt'), $('#countPt')]]
    let request
    let version

    function message(text, error = true) {
      status.classList.toggle('error', error)
      if (status.textContent !== text) status.textContent = text
    }

    function stale() {
      submit.disabled = enabled.disabled = true
      for (const [, field] of lists) field.readOnly = true
      message('Capture or settings changed. Close and reopen the glossary while paused to load the latest terms.')
    }

    function update() {
      const g = state.glossary
      $('#glossaryRow').hidden = !g
      if (!g) return
      const paused = state.status === 'paused'
      edit.disabled = !paused
      const counts = g.en || g.pt ? 'English ' + g.en + ' (Whisper fits ' + g.whisper_en + ') · Portuguese ' +
        g.pt + ' (Whisper fits ' + g.whisper_pt + ')' : 'Add names and technical terms'
      $('#glossarySummary').textContent = (g.enabled ? 'On' : 'Off') + ' · ' + counts + (paused ? '' : ' · Pause capture to edit.')
      if (dialog.open && !cancel.disabled && (!paused || version < state.version)) stale()
    }

    function draft() {
      const glossary = { enabled: enabled.checked }
      let problem = ''
      for (const [key, field, count] of lists) {
        const { terms, whisper, error } = glossaryTerms(field.value)
        field.setAttribute('aria-invalid', String(!!error))
        count.textContent = error ? '' : terms.length + ' of 100 · Whisper fits ' + whisper
        if (error) problem ||= field.labels[0].textContent + ' · ' + error
        glossary[key] = terms
      }
      if (!problem && glossary.enabled && !glossary.en.length && !glossary.pt.length) {
        problem = 'Add a term or turn the glossary off before saving.'
      }
      message(problem)
      submit.disabled = !!problem
      return glossary
    }

    function wipe() {
      request?.abort()
      version = undefined
      form.reset()
      fields.hidden = submit.disabled = true
      fields.inert = enabled.disabled = cancel.disabled = false
      for (const [, field, count] of lists) {
        field.readOnly = false
        field.removeAttribute('aria-invalid')
        count.textContent = ''
      }
      message('')
    }

    signal.addEventListener('abort', wipe, { once: true })
    // The queued close event can arrive after the next editor has opened.
    dialog.onbeforetoggle = event => { if (event.newState === 'closed') wipe() }
    dialog.oncancel = event => { if (cancel.disabled) event.preventDefault() }
    edit.onclick = async () => {
      if (dialog.open || state.status !== 'paused') return
      request = new AbortController()
      const { signal } = request
      message('Loading glossary…', false)
      dialog.showModal()
      try {
        const data = await api('/glossary', undefined, { signal })
        if (signal.aborted || !active() || !dialog.open) return
        version = data.version
        if (state.status !== 'paused' || version < state.version || enabled.disabled) return stale()
        enabled.checked = data.glossary.enabled
        for (const [key, field] of lists) field.value = data.glossary[key].join('\n')
        fields.hidden = false
        draft()
        enabled.focus()
      } catch (e) {
        if (!signal.aborted && active() && dialog.open) {
          if (e.status === 409) stale()
          else message('Could not load the glossary. Close and try again.')
        }
      }
    }
    form.oninput = draft
    form.onsubmit = event => {
      event.preventDefault()
      if (submit.disabled || fields.hidden || enabled.disabled) return
      if (state.status !== 'paused' || version < state.version) return stale()
      const glossary = draft()
      if (submit.disabled) return
      fields.inert = submit.disabled = cancel.disabled = true
      message('Saving glossary…', false)
      run(async () => {
        try {
          const next = await api('/glossary', { version, glossary }, { method: 'PUT', signal: request.signal })
          if (!active()) return
          dialog.close()
          render(next)
          if (active()) notice('Glossary saved.')
        } catch (e) {
          if (!active() || !dialog.open) return
          fields.inert = submit.disabled = cancel.disabled = false
          if (e.status === 409) {
            stale()
            refresh()
          } else message(e.status === 400 ? 'Check the phrases and their lengths, then try again.' : 'Could not save the glossary. Try again.')
        }
      })
    }
    return update
  }

  async function editCopyFormat() {
    const dialog = $('#format')
    const previous = await api('/copy-format')
    if (!active() || dialog.open) return
    const { timestamp, aliases } = structuredClone(previous)
    const field = $('#timestamp')
    const mask = $('#mask')
    const source = $('#aliasSource')
    const alias = $('#alias')
    const error = $('#formatError')
    const submit = $('#saveFormat')
    const names = new Map(Array.from($('#origin').options).filter(o => o.value).map(o => [o.value, o.text]))
    const sources = new Map(names)
    for (const [id, name] of Object.entries(aliases)) {
      if (!sources.has(id)) sources.set(id, name + ' (unavailable)')
    }
    source.replaceChildren(...Array.from(sources, ([id, name]) => new Option(name, id)))
    $('#aliasFields').hidden = !source.options.length
    field.value = [...field.options].some(o => o.value === timestamp) ? timestamp : 'custom'
    mask.value = timestamp || '[HH:mm:ss]'
    const pattern = () => field.value === 'custom' ? mask.value.trim() : field.value
    const example = { YYYY: '2026', YY: '26', MM: '12', DD: '21', HH: '14', mm: '06', ss: '31', Z: '-03:00' }
    const tokens = /YYYY|YY|MM|DD|HH|mm|ss|Z/g
    function preview() {
      $('#customStamp').hidden = field.value !== 'custom'
      const stamp = pattern()
      const valid = stamp.match(tokens) && !/[^ .,:/_\[\]()T-]/.test(stamp.replace(tokens, ''))
      error.textContent = ''
      if (field.value === 'custom' && !valid) error.textContent = 'Use timestamp tokens and separators, for example [HH:mm:ss].'
      else if (Object.values(aliases).some(value => [...value].length > 64)) error.textContent = 'Use up to 64 characters per alias.'
      else if (Object.keys(aliases).length > 64) error.textContent = 'Keep up to 64 aliases. Clear one before adding another.'
      submit.disabled = !!error.textContent
      const name = alias.value.trim() || names.get(source.value) || 'Source'
      $('#formatPreview').textContent = [stamp.replace(tokens, token => example[token]), name, 'See you tomorrow.'].filter(Boolean).join(' · ')
    }
    source.onchange = () => {
      alias.placeholder = names.get(source.value) || 'Original name'
      alias.value = aliases[source.value] ?? ''
      preview()
    }
    alias.oninput = () => {
      if (alias.value.trim()) aliases[source.value] = alias.value.trim()
      else delete aliases[source.value]
      preview()
    }
    field.onchange = mask.oninput = preview
    source.onchange()
    const form = $('#copyPreferences')
    $('#cancelFormat').onclick = () => dialog.close()
    dialog.oncancel = event => { if (form.inert) event.preventDefault() }
    form.onsubmit = event => {
      event.preventDefault()
      if (form.inert || submit.disabled) return
      form.inert = true
      run(async () => {
        try {
          await api('/copy-format', { previous, format: { timestamp: pattern(), aliases } }, { method: 'PUT' })
          if (!active()) return
          dialog.close()
          notice('Copy format saved.')
        } catch (e) {
          if (!active()) return
          error.textContent = e.status === 409 ? 'Copy format changed in another window. Close and reopen it to load the new settings.' :
            e.status === 400 ? 'Check the timestamp and aliases. Use one line per alias.' : 'Could not save the copy format. Try again.'
        } finally {
          form.inert = false
        }
      })
    }
    dialog.showModal()
  }

  let copying
  document.addEventListener('copy', () => {
    if (!$('#clipboard')?.open) copying?.abort()
  }, { signal })
  function copy(scope, title, fields = {}, immediate = false) {
    copying?.abort()
    const pending = copying = new AbortController()
    const dialog = $('#clipboard')
    $('#scopes').close()
    const write = $('#write')
    const feedback = $('#feedback')
    const text = $('#part')
    $('#copyScope').textContent = title
    $('#summary').textContent = 'Preparing lines…'
    feedback.textContent = text.value = ''
    write.disabled = true
    write.textContent = 'Copy'
    const options = { signal: pending.signal }
    pending.signal.addEventListener('abort', () => {
      text.value = ''
      write.onclick = null
    }, { once: true })
    function preview() {
      if (!dialog.open) dialog.showModal()
    }
    dialog.onclose = () => pending.abort()
    if (!immediate) preview()
    run(async () => {
      const plan = await api('/copy', { scope, ...fields, offset_minutes: -new Date().getTimezoneOffset() }, options)
      const direct = immediate && scope === 'selected' && plan.parts === 1 && !plan.more
      if (!direct) preview()
      const count = plan.count + (plan.count === 1 ? ' line' : ' lines')
      $('#summary').textContent = count + (plan.count ? ' · ' + stamp(plan.start_ms) + ' to ' + stamp(plan.end_ms) : '') +
        (plan.more || fields.from_seq ? '\nFinals ' + plan.from_seq + ' to ' + plan.through_seq + ' of ' + plan.high_water + (plan.more ? '. More ranges remain.' : '.') : '') +
        (plan.unavailable ? '\n' + plan.unavailable + ' lines expired or unavailable.' : '')
      if (!plan.parts) return
      const path = '/copy/' + encodeURIComponent(plan.id)
      let index = 0
      let written = false
      async function prepare() {
        text.value = ''
        const part = await api(path + '/part', { index }, options)
        text.value = part.text
        write.disabled = false
        write.textContent = plan.parts > 1 ? 'Copy part ' + (index + 1) + ' of ' + plan.parts : 'Copy'
        if (dialog.open) write.focus()
      }
      async function writePart() {
        checkPrivacy(plan.privacy)
        if (pending.signal.aborted || (!direct && !dialog.open)) return
        write.disabled = true
        if (!written) {
          try {
            await navigator.clipboard.writeText(text.value)
          } catch {
            if (!active() || pending.signal.aborted) return
            preview()
            feedback.textContent = 'Clipboard blocked. Press Ctrl+C to copy manually. Copy new will stay unchanged.'
            text.focus()
            text.select()
            write.disabled = false
            return
          }
          written = true
        }
        if (!active() || pending.signal.aborted || (!direct && !dialog.open)) return
        let ack
        try {
          ack = await api(path + '/ack', { index }, options)
        } catch (error) {
          if (pending.signal.aborted || !active()) return
          preview()
          if (error.status === 409) {
            feedback.textContent = 'Copied, progress unconfirmed. The preview expired or changed. Prepare a fresh copy.'
            return
          }
          feedback.textContent = 'Copied, progress unconfirmed. Retry to confirm this part.'
          write.disabled = false
          write.textContent = 'Retry confirmation'
          return
        }
        if (ack.complete) {
          refresh()
          if (plan.more) {
            text.value = ''
            feedback.textContent = 'Copied ' + count + '. Paste before continuing with the next range.'
            write.disabled = false
            write.textContent = 'Preview next range'
            write.onclick = () => {
              pending.abort()
              copy(scope, title, { from_seq: plan.through_seq + 1 })
            }
            write.focus()
          } else {
            if (dialog.open) dialog.close()
            else pending.abort()
            notice('Copied ' + count + '.')
          }
        } else {
          index++
          written = false
          feedback.textContent = 'Part ' + index + ' copied. Paste before copying the next part.'
          await prepare()
        }
      }
      write.onclick = () => run(writePart)
      await prepare()
      if (direct) await writePart()
    })
  }

  let lease
  let player
  let audioUrl
  function stop() {
    player?.abort()
    player = null
    const audio = $('audio')
    if (audioUrl) {
      audio.onended = null
      audio.pause()
      audio.removeAttribute('src')
      audio.load()
      audio.hidden = true
      URL.revokeObjectURL(audioUrl)
      audioUrl = null
    }
    if (lease) {
      const path = '/playback/' + encodeURIComponent(lease)
      lease = null
      if (active()) run(() => api(path, undefined, { method: 'DELETE' }))
      else fetch(base + path, {
        method: 'DELETE', headers: headers(), keepalive: true, credentials: 'omit', redirect: 'error',
      }).catch(() => {})
    }
  }

  async function play(turn) {
    const button = $('#play')
    if (player) {
      stop()
      button.textContent = 'Play'
      $('#availability').textContent = state.status === 'paused' ? 'Playback stopped. Capture remains paused.' : 'Playback cancelled.'
      return
    }
    player = new AbortController()
    const request = player.signal
    button.textContent = 'Stop playback'
    $('#availability').textContent = 'Waiting for capture to pause…'
    try {
      if (state.status !== 'paused') await control('pause')
      request.throwIfAborted()
      if (state.status !== 'paused') {
        stop()
        button.textContent = 'Retry playback'
        $('#availability').textContent = 'Capture has not confirmed the pause. Try again when paused.'
        return
      }
      const result = await api('/playback', selection(turn))
      if (request.aborted) return api('/playback/' + encodeURIComponent(result.id), undefined, { method: 'DELETE' })
      lease = result.id
      const data = await api('/turns/' + encodeURIComponent(turn.id) + '/audio', undefined, {
        signal: request, headers: { 'X-Playback-Id': lease }, audio: true,
      })
      request.throwIfAborted()
      const audio = $('audio')
      audioUrl = URL.createObjectURL(data)
      audio.src = audioUrl
      audio.hidden = false
      $('#availability').textContent = 'Capture paused. Stop playback before resuming capture.'
      audio.onended = () => button.click()
      await audio.play()
    } catch (error) {
      if (request.aborted) return
      stop()
      button.textContent = 'Retry playback'
      throw error
    }
  }

  function openPassage(turn) {
    const dialog = $('#passage')
    $('#time').textContent = stamp(turn.start_ms)
    $('#details').textContent = turn.source + ' · ' + language(turn.language) + ' · ' +
      ((turn.end_ms - turn.start_ms) / 1000).toFixed(1) + ' s'
    const tab = tabLabel(turn.tab)
    if (tab) $('#details').append('\n' + tab)
    $('#wordDetails').open = false
    $('#wordDetails').hidden = !turn.words?.length
    const wordRows = $('#wordRows')
    wordRows.replaceChildren()
    for (const word of turn.words ?? []) {
      const row = wordRows.insertRow()
      const text = row.insertCell()
      text.textContent = word.text
      text.lang = turn.language
      for (const value of [word.start_ms, word.end_ms, word.probability]) {
        row.insertCell().textContent = value ?? 'Unknown'
      }
    }
    $('#words').textContent = turn.text ?? 'Text unavailable'
    $('#words').lang = turn.language
    $('#availability').textContent = ({
      ready: 'Audio available', expired: 'Audio expired', none: 'No audio saved',
      unavailable: 'Audio unavailable. Check local storage and try again.',
    })[turn.audio] ?? 'Audio unavailable'
    $('#play').hidden = turn.audio !== 'ready'
    $('#play').textContent = state.status === 'paused' ? 'Play' : 'Pause capture and play'
    $('#play').onclick = () => run(() => play(turn))
    $('#copyOne').disabled = !turn.text
    $('#copyOne').onclick = () => copy('selected', 'Selected passage', { selected: [selection(turn)] })
    $('#context').onclick = () => { dialog.close(); dashboard.context(turn) }
    $('#remove').onclick = () => run(async () => {
      const preview = await api('/deletions/preview', { selected: [selection(turn)] })
      if (!dialog.open) return
      const effect = preview.sources.join(', ') + '\n' + stamp(preview.start_ms) + ' to ' + stamp(preview.end_ms) +
        '\n' + preview.count + ' passages · ' + preview.clips + ' clips\n\nThis permanently deletes the local records. Copies already on the clipboard remain.'
      if (await ask('Delete this passage?', effect, 'Delete', true)) {
        stop()
        await api('/deletions', { id: preview.id })
        invalidate()
      }
    })
    dialog.onclose = stop
    dialog.showModal()
  }

  function mount() {
    $('#gate').hidden = true
    $('#root').replaceChildren($('#panel').content.cloneNode(true))
    if (localTest) {
      const lock = $('#lock_capture')
      lock.disabled = true
      lock.closest('label').replaceChildren(lock, ' This test ends when Windows locks.')
    }
    dashboard = transcripts({ api, run, copy, show, signal, openPassage })
    charts = metrics(api, signal)
    updateGlossary = glossaryEditor()
    for (const button of document.querySelectorAll('nav button')) button.onclick = () => show(button.dataset.page)
    for (const button of document.querySelectorAll('.copyFormat')) button.onclick = () => run(editCopyFormat)
    const compact = matchMedia('(width < 62rem)')
    const monitor = $('#monitor')
    const updateLayout = () => { monitor.popover = compact.matches ? 'auto' : null }
    updateLayout()
    compact.addEventListener('change', updateLayout, { signal })
    $('#manage').onclick = () => {
      if (monitor.matches(':popover-open')) monitor.hidePopover()
      show('settings')
    }
    $('#reset').onclick = loadSettings
    $('#model').onchange = () => {
      const device = $('#device')
      if (!device.disabled) whisperDevice = device.value
      device.value = $('#model').value === 'nemotron' ? 'cuda' : whisperDevice
      updateModel()
    }
    $('#preferences').onsubmit = e => { e.preventDefault(); run(save) }
    $('#discover').onclick = () => run(async () => {
      const { sources } = await api('/sources')
      listSources(sources, readSources())
    })
    $('#exit').onclick = signOut
    $('#control').onclick = () => {
      if (state.status !== 'paused') return run(() => control('pause'))
      if (missingModel(state.settings.model)) {
        show('settings')
        return $('#model').focus()
      }
      if (!state.settings.sources.length) return show('settings')
      run(async () => {
        const settings = state.settings
        const version = state.version
        const effect = scope(settings) + '\n\n' + $('#engine').textContent + '\n' + effectiveRetention() + '\n' +
          lockNotice(settings) + (localTest ? ' Closing this dashboard also ends the test.' : ' Closing the dashboard does not stop recording.')
        if (await ask('Start capture?', effect, 'Start capture')) {
          if (state.version !== version) return notice('Settings changed. Check the sources and start again.')
          await control('resume', version)
        }
      })
    }
    render(state)
    show(!state.settings.sources.length && page === 'live' ? 'settings' : page)
  }

  signal.addEventListener('abort', () => {
    clearTimeout(heartbeat)
    clearTimeout(refreshTimer)
    stop()
  })
  try {
    $('#pair button').disabled = true
    $('#issue').textContent = 'Connecting…'
    if (code) {
      $('#code').value = ''
      token = (await api('/session', { code })).token
      if (!token) throw new Error('Missing session')
    }
    state = await api('/state')
    signal.throwIfAborted()
    // Keep the snapshot private until the event stream confirms the login and privacy version.
    await events()
  } catch (error) {
    if (!active()) return
    clear(token ? offline : error.status === 429 ? 'Too many attempts. Try again in a minute.' :
      'Pairing failed. ' + newCode)
  }
}
