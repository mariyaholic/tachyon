import {search, fileRow} from './index.mjs'

const $ = id => document.getElementById(id)

function drawTimeline(files, steps) {
  const svg = $('timeline')
  function draw(tag, attributes, label = '') {
    const el = document.createElementNS(svg.namespaceURI, tag)
    for (const [key, value] of Object.entries(attributes)) el.setAttribute(key, value)
    el.textContent = label
    svg.append(el)
    return el
  }
  const hits = steps.map(step => search(files, step.query).literal.length)
  const peak = Math.max(...hits)
  const bars = []
  let elapsed = 0, path = 'M0 214'
  // Equal detents for the six edits. Labels show cumulative scripted time.
  steps.forEach(({query, intervalMs}, i) => {
    elapsed += intervalMs
    const x = 100 + i * 200
    const y = Math.round(192 - 122 * hits[i] / peak)
    const attrs = {x, 'text-anchor':'middle'}
    draw('text', {...attrs, y:31}, query)
    draw('text', {...attrs, y:259}, elapsed + ' ms')
    bars.push(draw('rect', {x:x-40, y, width:80, height:214-y}))
    draw('text', {x:x+50, y:y+10, class:'hits'}, hits[i])
    draw('path', {d:'M' + x + ' 42V226', stroke:'#a8998a', 'stroke-dasharray':'4 8'})
    path += 'H' + (x-40) + 'V' + y + 'h80V214'
  })
  draw('path', {d:path + 'H1200', fill:'none', stroke:'#b5dc3c', 'stroke-width':2})
  const head = draw('path', {d:'M-11 0H11L0 14Z M0 0V280 M-11 280H11L0 266Z', stroke:'#d3f07a', fill:'#d3f07a','stroke-width':3})
  return position => {
    bars.forEach((bar,i) => bar.setAttribute('fill', i === position ? '#b5dc3caa' : '#b5dc3c35'))
    head.setAttribute('transform', 'translate(' + (100 + position * 200) + ' 0)')
  }
}

export function start(files, {steps}) {
  const paint = drawTimeline(files, steps)
  let position = 0, playing = false, timer, due, remaining

  function controls() {
    const active = document.activeElement
    $('play').disabled = playing
    $('pause').disabled = !playing
    $('step').disabled = position === steps.length - 1
    $('reset').disabled = !position && !playing
    if (active?.disabled) $(playing ? 'pause' : 'play').focus({preventScroll:true})
  }
  function select(index) {
    clearTimeout(timer)
    position = index
    const {query, intervalMs} = steps[index]
    $('scrub').value = index + 1
    $('scrub').setAttribute('aria-valuetext', 'Step ' + (index + 1) + ', ' + query)
    $('typed').textContent = query
    $('position').textContent = 'STEP ' + (index + 1) + ' / ' + steps.length
    $('interval').textContent = intervalMs + ' ms'
    const start = performance.now()
    const {literal, close} = search(files, query)
    const duration = performance.now() - start
    $('response').textContent = duration < .01 ? '< 0.01 ms' : duration.toFixed(2) + ' ms'
    $('matches').replaceChildren(...literal.concat(close).slice(0, 4).map(file => fileRow(file, query)))
    $('summary').textContent = literal.length + ' literal · ' + close.length + ' close'
    paint(index)
    remaining = steps[index + 1]?.intervalMs
    if (remaining === undefined) playing = false
    if (playing) schedule()
    controls()
  }
  function schedule() {
    due = performance.now() + remaining
    timer = setTimeout(() => select(position + 1), remaining)
  }
  $('play').onclick = () => {
    playing = true
    if (position === steps.length - 1) select(0)
    else schedule()
    controls()
  }
  $('pause').onclick = () => {
    playing = false
    clearTimeout(timer)
    remaining = Math.max(0, due - performance.now())
    controls()
  }
  function seek(index) {
    playing = false
    select(index)
  }
  $('step').onclick = () => seek(position + 1)
  $('reset').onclick = () => seek(0)
  $('scrub').oninput = event => seek(Number(event.target.value) - 1)
  select(0)
}
