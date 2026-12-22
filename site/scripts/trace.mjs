import {loadFiles, loadJSON, fileRow, search} from './index.mjs'

const $ = id => document.getElementById(id)

function drawTimeline(steps) {
  const svg = $('timeline')
  const total = steps.reduce((sum, step) => sum + step.intervalMs, 0)
  let elapsed = 0
  function element(tag, attributes, text) {
    const node = document.createElementNS('http://www.w3.org/2000/svg', tag)
    for (const [key, value] of Object.entries(attributes)) node.setAttribute(key, value)
    if (text) node.textContent = text
    svg.append(node)
    return node
  }
  element('path', {d: 'M60 140H1140', stroke: 'var(--line-strong)', 'stroke-width': 3})
  return steps.map(({query, intervalMs}, i) => {
    elapsed += intervalMs
    const x = 60 + 1080 * elapsed / total
    const anchor = i === steps.length - 1 ? 'end' : 'middle'
    const attrs = {x, 'text-anchor': anchor, fill: 'currentColor'}
    element('text', {...attrs, y: 70}, query)
    element('text', {...attrs, y: 230}, elapsed + ' ms')
    const item = document.createElement('li')
    item.textContent = query + ' · ' + elapsed + ' ms'
    $('timestamps').append(item)
    return element('path', {d: 'M' + (x - 15) + ' 176l20 -72h11l-20 72z'})
  })
}

export async function start() {
  const [files, trace] = await Promise.all([loadFiles(), loadJSON('../assets/fixtures/trace.json')])
  for (const [key, label] of Object.entries({build: 'Build', environment: 'Environment',
    index: 'Index', inputTiming: 'Input timing', captureMethod: 'Capture method'})) {
    const term = document.createElement('dt'), value = document.createElement('dd')
    term.textContent = label
    value.textContent = trace[key]
    $('provenance').append(term, value)
  }

  const {steps} = trace
  const markers = drawTimeline(steps)
  let position = -1, playing = false, timer, due, remaining
  function controls() {
    const active = document.activeElement
    $('play').disabled = playing
    $('pause').disabled = !playing
    $('step').disabled = position === steps.length - 1
    $('reset').disabled = position < 0 && !playing
    if (active?.disabled) $(playing ? 'pause' : 'play').focus({preventScroll: true})
  }
  function render() {
    const step = steps[position]
    $('typed').textContent = step?.query || 'Ready'
    $('position').textContent = (position + 1) + ' / ' + steps.length
    $('interval').textContent = step ? step.intervalMs + ' ms' : 'Pending'
    $('response').textContent = 'Pending'
    $('matches').replaceChildren()
    $('summary').textContent = 'Press Play or Step to begin.'
    markers.forEach((marker, i) => marker.setAttribute('fill', i === position ? 'var(--accent)' : 'var(--muted)'))
    if (!step) return
    const start = performance.now()
    const {literal, close} = search(files, step.query)
    const duration = performance.now() - start
    $('response').textContent = duration < 0.01 ? '< 0.01 ms' : duration.toFixed(2) + ' ms'
    for (const file of literal.slice(0, 5)) $('matches').append(fileRow(file, step.query))
    $('summary').textContent = literal.length + ' literal · ' + close.length + ' close · ' + Math.min(literal.length, 5) + ' shown'
  }
  function advance() {
    position++
    render()
    remaining = steps[position + 1]?.intervalMs
    if (remaining === undefined) playing = false
    if (playing) schedule()
    controls()
  }
  function schedule() {
    due = performance.now() + remaining
    timer = setTimeout(advance, remaining)
  }
  $('play').onclick = () => {
    playing = true
    if (position === steps.length - 1) position = -1
    if (position < 0) advance()
    else schedule()
    controls()
  }
  $('pause').onclick = () => {
    playing = false
    clearTimeout(timer)
    remaining = Math.max(0, due - performance.now())
    controls()
  }
  $('step').onclick = () => {
    clearTimeout(timer)
    playing = false
    advance()
  }
  $('reset').onclick = () => {
    clearTimeout(timer)
    playing = false
    position = -1
    render()
    controls()
  }
  render()
  controls()
}
