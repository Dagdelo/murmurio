export const $ = selector => document.querySelector(selector)
export const language = code => ({ en: 'English', pt: 'Portuguese' })[code] ?? code
export const clock = ms => new Date(ms).toLocaleTimeString('en-GB')
export const stamp = ms => new Date(ms).toLocaleString('en-GB', { dateStyle: 'short', timeStyle: 'long' })
export const selection = ({ id, revision }) => ({ id, revision })

export function element(tag, text, className) {
  const el = document.createElement(tag)
  if (text != null) el.textContent = text
  if (className) el.className = className
  return el
}

export function icon(id) {
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
  svg.setAttribute('aria-hidden', 'true')
  const use = document.createElementNS(svg.namespaceURI, 'use')
  use.setAttribute('href', '#' + id)
  svg.append(use)
  return svg
}

export function tabLabel(tab) {
  if (tab?.kind === 'title' && tab.title) return 'Tab · ' + tab.title
  if (tab?.kind === 'mixed') return 'Multiple tabs'
  if (tab?.kind === 'unknown') return 'Tab unknown'
  return ''
}

function line(turn, history) {
  const row = element('tr')
  const time = element('td', clock(turn.start_ms), 'time')
  time.title = stamp(turn.start_ms)
  if (history) time.append(element('small', new Date(turn.start_ms).toLocaleDateString()), element('small', time.title.split(' ').at(-1)))
  const source = element('td', turn.source, 'source')
  source.classList.toggle('mic', turn.source_id === 'mic')
  const tab = tabLabel(turn.tab)
  if (tab) source.append(element('small', tab))
  const words = element('td', turn.text ?? 'Text unavailable', 'text')
  words.lang = turn.language
  const select = row.insertCell()
  if (turn.final_seq != null && turn.text) {
    const input = element('input')
    input.type = 'checkbox'
    input.value = turn.id
    input.turn = turn
    input.setAttribute('aria-label', 'Select ' + turn.source + ' at ' + time.title)
    select.append(input)
    row.title = 'Click to copy · Ctrl + click to toggle · Shift + click for a range · Ctrl + C to copy the selection'
  }
  if (history) {
    source.append(element('small', language(turn.language)))
    row.append(time, source, words)
  } else {
    if (turn.final_seq == null) {
      row.className = 'preview'
      words.append(element('small', 'Preview'))
    }
    row.append(time, source, element('td', language(turn.language), 'language'), words)
  }
  return row
}

function options(selector, sources, all) {
  const field = $(selector)
  const selected = field.value
  if (selected && !sources.has(selected)) sources.set(selected, field.selectedOptions[0].text)
  const list = Array.from(sources, ([id, name]) => new Option(name, id))
  if (all) list.unshift(new Option('All sources', ''))
  field.replaceChildren(...list)
  if (sources.has(selected)) field.value = selected
}

function rowSelection(body, button, clear, copy, changed) {
  const selected = new Map()
  const region = body.closest('.scroll')
  let anchor

  function sync() {
    for (const box of body.querySelectorAll('input')) box.checked = selected.has(box.value)
    button.disabled = !selected.size
    button.textContent = selected.size ? 'Copy selected · ' + selected.size : 'Copy selected'
    clear.hidden = !selected.size
    changed()
  }
  function reset() {
    selected.clear()
    anchor = undefined
    sync()
  }
  function copyRows(immediate) {
    if (selected.size) copy('selected', 'Selected lines', { selected: Array.from(selected.values(), selection) }, immediate)
  }
  button.onclick = () => copyRows(false)
  clear.onclick = reset
  body.onmousedown = event => {
    if (event.button === 0 && event.shiftKey && !event.target.closest('button')) event.preventDefault()
  }
  body.onclick = event => {
    if (event.target.closest('button') || event.altKey) return
    const box = event.target.closest('tr')?.querySelector('input')
    if (!box) return
    const toggle = event.ctrlKey || event.metaKey
    const plain = !toggle && !event.shiftKey && event.target !== box
    if (plain && !getSelection().isCollapsed) return
    if (!plain) box.focus({ preventScroll: true })
    else region.focus({ preventScroll: true })
    if (event.shiftKey) {
      const boxes = [...body.querySelectorAll('input')]
      const start = boxes.findIndex(item => item.value === anchor)
      const end = boxes.indexOf(box)
      if (!toggle) selected.clear()
      if (start < 0) anchor = box.value
      const from = start < 0 ? end : start
      for (const item of boxes.slice(Math.min(from, end), Math.max(from, end) + 1)) {
        selected.set(item.value, item.turn)
      }
    } else {
      anchor = box.value
      if (plain) selected.clear()
      if (selected.has(box.value)) selected.delete(box.value)
      else selected.set(box.value, box.turn)
    }
    sync()
    if (plain) copyRows(true)
  }
  region.onkeydown = event => {
    if (event.target !== region && !event.target.matches('input[type=checkbox]')) return
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'c' && !event.shiftKey && !event.altKey &&
        selected.size && getSelection().isCollapsed) {
      event.preventDefault()
      copyRows(true)
    }
  }
  return { selected, reset }
}

export function transcripts({ api, run, copy, show, signal, openPassage }) {
  const lines = $('#lines')
  const { selected } = rowSelection(lines, $('#copySelected'), $('#clearSelected'), copy, draw)
  const history = rowSelection($('#results'), $('#copyHistory'), $('#clearHistory'), copy, () => {
    $('#copyHistory').hidden = $('#copyHistory').disabled
  })
  const scroller = $('#live .scroll')
  const mounted = new Map()
  let frozen = false
  let seen = 0
  let snapshot
  let sourceKey

  function buttons() {
    $('#freeze').textContent = frozen ? 'Resume updates' : 'Pause updates'
    $('#latest').hidden = !frozen
    const count = Math.max(0, snapshot.store.high_water - seen)
    $('#following').textContent = frozen ? count + ' newer lines' : 'Following live'
  }

  function draw() {
    const { rows, previews, status, store } = snapshot
    const source = $('#source').value
    const lang = $('#language').value
    if (!frozen) seen = store.high_water
    const visible = [...rows.slice(-500), ...previews]
      .filter(t => (!source || t.source_id === source) && (!lang || t.language === lang))
      .toSorted((a, b) => a.start_ms - b.start_ms || a.id.localeCompare(b.id))
    const ids = new Set(visible.map(turn => turn.id))
    for (const [id, item] of mounted) {
      if (!ids.has(id)) {
        item.node.remove()
        mounted.delete(id)
      }
    }
    for (const [i, current] of visible.entries()) {
      const id = current.id
      const turn = selected.get(id) ?? current
      const pending = turn.revision !== current.revision
      const item = mounted.get(id)
      let node = item?.node
      if (!item || turn.revision !== item.turn.revision || turn.text !== item.turn.text ||
          turn.tab?.kind !== item.turn.tab?.kind || turn.tab?.title !== item.turn.tab?.title ||
          turn.final_seq !== item.turn.final_seq || item.pending !== pending) {
        node = line(turn, false)
        const input = node.querySelector('input')
        if (input) input.checked = selected.has(id)
        if (pending) node.lastChild.append(element('small', 'Correction pending · deselect to see latest'))
        const focused = item?.node.contains(document.activeElement)
        item?.node.replaceWith(node)
        mounted.set(id, { node, turn, pending })
        if (focused) input?.focus({ preventScroll: true })
      }
      if (lines.children[i] !== node) lines.insertBefore(node, lines.children[i] ?? null)
    }
    const empty = $('#empty')
    empty.hidden = !!visible.length
    if (!visible.length) {
      const waiting = status === 'listening'
      empty.replaceChildren(icon('wave'), element('strong', source || lang ? 'No matching lines' :
        waiting ? 'Listening for speech' : 'No transcript yet'),
        source || lang ? 'Try another source or language.' : waiting ? 'Speech will appear here as it arrives.' :
        'Choose your sources in Settings, then start capture.')
    }
    buttons()
    if (!frozen) scroller.scrollTop = scroller.scrollHeight
  }

  function update(state) {
    snapshot = state
    const sources = new Map([...state.settings.sources, ...state.available].map(s => [s.id, s.name]))
    for (const t of state.rows) sources.set(t.source_id, t.source)
    const key = JSON.stringify([...sources])
    if (key !== sourceKey) {
      sourceKey = key
      options('#source', sources, true)
      options('#origin', sources, true)
      options('#oneSource', sources, false)
      $('#copySource').disabled = !sources.size
    }
    $('#copyNew span').textContent = 'Copy new · ' + state.store.new_count
    $('#copyNew').disabled = !state.store.new_count && !state.store.unavailable
    if (frozen) {
      buttons()
      for (const turn of state.rows) {
        const previous = selected.get(turn.id)
        const item = mounted.get(turn.id)
        if (previous && item && !item.pending && previous.revision !== turn.revision) {
          item.pending = true
          item.node.lastChild.append(element('small', 'Correction pending · deselect to see latest'))
        }
      }
    } else draw()
  }

  function freeze() {
    if (!frozen && snapshot && !$('#live').hidden) {
      frozen = true
      buttons()
    }
  }
  scroller.onscroll = () => {
    if (scroller.scrollTop + scroller.clientHeight < scroller.scrollHeight - 4) freeze()
  }
  lines.addEventListener('focusin', freeze)
  document.addEventListener('selectionchange', () => {
    if (!getSelection().isCollapsed && lines.contains(getSelection().anchorNode)) freeze()
  }, { signal })
  $('#latest').onclick = () => {
    frozen = false
    draw()
    scroller.focus({ preventScroll: true })
  }
  $('#freeze').onclick = () => frozen ? $('#latest').click() : freeze()
  $('#source').onchange = $('#language').onchange = draw
  $('#copyNew').onclick = () => copy('new', 'New lines · all sources')
  $('#copyAll').onclick = () => copy('all', 'All retained lines · all sources')
  $('#copySource').onclick = () => {
    const source = $('#oneSource')
    copy('source', source.selectedOptions[0].text + ' · all retained dates', { search: { source_id: source.value } })
  }

  let pages = [null]
  let next
  let query
  let timer
  let searchRequest
  $('#zone').textContent = 'Local time · ' + Intl.DateTimeFormat().resolvedOptions().timeZone
  const filters = $('#filters')
  function search(restart = true, target = null) {
    clearTimeout(timer)
    searchRequest?.abort()
    searchRequest = new AbortController()
    const request = searchRequest.signal
    const results = $('#results')
    const empty = $('#noResults')
    results.replaceChildren()
    history.reset()
    empty.hidden = false
    empty.textContent = 'Searching…'
    $('#next').disabled = $('#prev').disabled = $('#copyResults').disabled = true
    if (restart) pages = [null]
    query = {
      query: $('#query').value.trim() || undefined, tab: $('#tab').value.trim() || undefined,
      source_id: $('#origin').value || undefined, language: $('#lang').value || undefined,
      from_ms: Date.parse($('#from').value) || undefined, to_ms: Date.parse($('#to').value) || undefined,
    }
    if (query.from_ms >= query.to_ms) {
      empty.textContent = 'Choose an end time after the start.'
      return
    }
    run(async () => {
      try {
        const response = await api('/history/search', { ...query, page: pages.at(-1) ?? undefined }, { signal: request })
        if (request.aborted) return
        next = response.next
        $('#next').disabled = !next
        $('#prev').disabled = pages.length < 2
        $('#copyResults').disabled = !response.rows.length
        $('#page').textContent = 'Page ' + pages.length + ' · ' + response.rows.length + (response.rows.length === 1 ? ' line' : ' lines')
        const sources = new Map(Array.from($('#origin').options).slice(1).map(o => [o.value, o.text]))
        for (const turn of response.rows) {
          sources.set(turn.source_id, turn.source)
          const row = line(turn, true)
          const button = element('button', 'Open')
          button.setAttribute('aria-label', 'Open passage at ' + stamp(turn.start_ms))
          button.onclick = () => openPassage(turn)
          row.insertCell().append(button)
          row.classList.toggle('anchor', target === turn.id)
          results.append(row)
        }
        options('#origin', sources, true)
        empty.hidden = !!response.rows.length
        empty.textContent = 'No matching lines. Clear filters to see all retained speech.'
        $('#history .scroll').scrollTop = 0
        if (!restart || target) (results.querySelector('.anchor button') ?? results.querySelector('button') ?? $('#query')).focus()
      } catch (error) {
        if (!request.aborted && !signal.aborted) empty.textContent = 'Search failed. Try Search again.'
        throw error
      }
    })
  }
  filters.oninput = () => {
    searchRequest?.abort()
    $('#next').disabled = $('#prev').disabled = $('#copyResults').disabled = true
    clearTimeout(timer)
    timer = setTimeout(search, 300)
  }
  signal.addEventListener('abort', () => clearTimeout(timer))
  filters.onsubmit = e => { e.preventDefault(); search() }
  filters.onreset = () => {
    clearTimeout(timer)
    timer = setTimeout(search, 0)
  }
  $('#next').onclick = () => { pages.push(next); search(false) }
  $('#prev').onclick = () => { pages.pop(); search(false) }
  $('#older').onclick = () => show('history')
  $('#copyResults').onclick = () => copy('results', 'All matching passages', { search: query })

  function context(turn) {
    for (const field of ['#query', '#tab', '#origin', '#lang']) $(field).value = ''
    for (const [field, ms] of [['#from', turn.start_ms - 30000], ['#to', turn.end_ms + 90000]]) {
      $(field).value = new Date(ms - new Date(ms).getTimezoneOffset() * 60000).toISOString().slice(0, 16)
    }
    search(true, turn.id)
  }
  return { update, draw, search, context }
}
