import { $, element, clock, stamp } from './live.js'

const descriptions = {
  first_text: ['First text', 'ms'], first_final: ['First final', 'ms'], queue: ['Queue wait', 'ms'],
  decode: ['Decode', 'ms'], commit: ['Commit', 'ms'], rtf: ['Real-time factor', '×'],
  gap: ['Audio gap', 'ms'], failure: ['Failures', ''], coverage: ['Coverage', '%'],
  cpu: ['CPU load', '%'], gpu: ['GPU load', '%'], memory: ['Service working memory', 'MiB'], host_memory: ['Host memory in use', 'MiB'],
  vram: ['Video memory', 'MiB'], free_bytes: ['Free disk space', 'MiB'],
  queue_depth: ['Queue depth', ''], restarts: ['Restarts', ''],
}

function graph(series, bins, { from_ms, to_ms }) {
  const figure = element('figure')
  const [name, unit] = descriptions[bins[0].metric]
  const format = value => value == null ? '—' :
    (unit === 'MiB' ? value / 1048576 : value).toLocaleString(undefined, { maximumFractionDigits: 3 })
  const total = bins.reduce((n, b) => n + b.count, 0)
  const missing = bins.reduce((n, b) => n + b.missing, 0)
  const fraction = total + missing ? (100 * total / (total + missing)).toFixed(1) + '%' : '—'
  const peak = Math.max(...bins.map(bin => bin.max ?? 0))
  const last = bins.at(-1)
  const subtitle = [series.split('|')[1], last.profile?.replace('_', ' ').toUpperCase()].filter(Boolean).join(' · ')
  figure.dataset.series = series
  figure.append(element('h2', name + ' · ' + subtitle),
    element('figcaption', 'Latest ' + format(last.latest) + ' ' + unit + ' · Peak ' + format(total ? peak : null) + ' ' + unit +
      ' · ' + total + ' samples · ' + missing + ' missing · ' + fraction + ' coverage'))
  const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg')
  svg.setAttribute('aria-hidden', 'true')
  svg.setAttribute('viewBox', '0 0 900 120')
  svg.setAttribute('preserveAspectRatio', 'none')
  const details = element('details')
  const scroll = element('div', null, 'scroll')
  scroll.tabIndex = 0
  scroll.setAttribute('role', 'region')
  scroll.setAttribute('aria-label', name + ' by time')
  const table = element('table')
  const head = table.createTHead().insertRow()
  for (const name of ['Local time', 'Bin', 'Latest', 'Median', 'P95', 'Peak', 'Samples', 'Missing', 'Percentiles']) {
    const header = element('th', name)
    header.scope = 'col'
    head.append(header)
  }
  const body = table.createTBody()
  const x = time => Math.max(0, Math.min(900, (time - from_ms) * 900 / (to_ms - from_ms)))
  for (const bin of bins) {
    const end = bin.at_ms + bin.bin_minutes * 60000
    const partial = bin.at_ms < from_ms || end > to_ms
    if (bin.p95 != null) {
      const bar = document.createElementNS(svg.namespaceURI, 'rect')
      const height = Math.max(1, bin.p95 / (peak || 1) * 117)
      bar.setAttribute('x', x(bin.at_ms))
      bar.setAttribute('y', 120 - height)
      bar.setAttribute('width', (x(end) - x(bin.at_ms)) * .86)
      bar.setAttribute('height', height)
      bar.setAttribute('fill', 'currentColor')
      bar.setAttribute('stroke', 'none')
      const title = document.createElementNS(svg.namespaceURI, 'title')
      title.textContent = stamp(bin.at_ms) + ' · P95 ' + format(bin.p95) + ' ' + unit
      bar.append(title)
      svg.append(bar)
    }
    const row = body.insertRow()
    for (const value of [stamp(bin.at_ms), bin.bin_minutes + ' min' + (partial ? ' · partial' : ''),
      ...[bin.latest, bin.p50, bin.p95, bin.max].map(format), bin.count, bin.missing, bin.estimated ? 'Estimated' : 'Raw']) {
      row.insertCell().textContent = value
    }
  }
  const widths = [...new Set(bins.map(bin => bin.bin_minutes))].join(', ')
  const kind = bins.some(bin => bin.estimated) ? 'includes estimates' : 'raw'
  scroll.append(table)
  details.append(element('summary', 'Show data table' + (unit ? ' (' + unit + ')' : '')), scroll)
  const plot = element('div', null, 'plot')
  const scale = element('small', null, 'scale')
  scale.append(element('span', format(peak)), element('span', format(peak / 2)), element('span', '0'))
  plot.append(scale, svg)
  const axis = element('small', null, 'axis')
  axis.append(element('span', clock(from_ms)), element('span', clock((to_ms + from_ms) / 2)), element('span', clock(to_ms)))
  figure.append(plot, axis, element('small', 'P95 · ' + widths + ' min bins · ' + kind + ' · ' + stamp(from_ms) + ' to ' + stamp(to_ms)), details)
  return figure
}

export function metrics(api, signal) {
  const form = $('#interval')
  const active = $('#auto')
  const window = $('#window')
  const graphs = $('#graphs')
  const status = $('#updated')
  let updated
  let timer
  let running = false
  let visible = false
  let delay = 10000
  let rerun = false
  let previous

  function schedule() {
    clearTimeout(timer)
    if (visible && active.checked && !signal.aborted) timer = setTimeout(refresh, delay)
  }

  async function refresh() {
    clearTimeout(timer)
    if (running) {
      rerun = true
      return
    }
    const duration = new FormData(form).get('window')
    const custom = duration === 'custom'
    const to_ms = custom ? Date.parse($('#until').value) : Date.now()
    const from_ms = custom ? Date.parse($('#since').value) : to_ms - duration * 60000
    if (!(to_ms > from_ms) || to_ms - from_ms > 366 * 86400000) {
      status.textContent = 'Choose a valid range of up to 366 days.'
      return
    }
    const bin_minutes = ({ 15: 1, 60: 5, 1440: 60, 10080: 360, 43200: 1440 })[duration] ??
      Math.min(1440, Math.max(1, Math.ceil((to_ms - from_ms) / 60000 / 100)))
    const query = { from_ms, to_ms, bin_minutes }
    running = true
    status.textContent = 'Refreshing…'
    try {
      const { bins } = await api('/metrics/query', query)
      if (signal.aborted || rerun) return
      const groups = Map.groupBy(bins, b => [b.metric, b.class, b.profile].join('|'))
      const key = JSON.stringify([duration, custom && query, bins])
      if (key !== previous) {
        const open = Array.from(graphs.querySelectorAll('details[open]'), el => el.parentNode.dataset.series)
        const focused = document.activeElement.closest('figure')?.dataset.series
        const figures = Array.from(groups, ([name, rows]) => graph(name, rows, query))
        graphs.replaceChildren(...figures)
        for (const fig of figures) {
          fig.querySelector('details').open = open.includes(fig.dataset.series)
          if (fig.dataset.series === focused) fig.querySelector('summary').focus({ preventScroll: true })
        }
        previous = key
      }
      $('#noMetrics').hidden = !!bins.length
      $('#noMetrics').textContent = 'No samples in this time range.'
      updated = clock(Date.now())
      status.textContent = 'Updated ' + updated
      delay = 10000
    } catch {
      if (signal.aborted) return
      delay = Math.min(60000, delay * 2)
      status.textContent = 'Refresh failed' + (updated ? ' · Last updated ' + updated : '') + '. Try a shorter range.'
    } finally {
      running = false
      if (rerun && visible && !signal.aborted) {
        rerun = false
        refresh()
      } else schedule()
    }
  }

  form.onsubmit = e => { e.preventDefault(); refresh() }
  window.onchange = () => {
    const custom = window.value === 'custom'
    for (const input of form.querySelectorAll('input[type=datetime-local]')) {
      input.parentElement.hidden = !custom
      input.required = custom
    }
    if (custom) clearTimeout(timer)
    else form.requestSubmit()
  }
  active.onchange = schedule
  signal.addEventListener('abort', () => clearTimeout(timer))
  return {
    visible(value) {
      visible = value
      if (visible) refresh()
      else clearTimeout(timer)
    },
  }
}
