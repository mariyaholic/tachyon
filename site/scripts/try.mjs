import {loadFiles, search, fileRow, formatSize} from './index.mjs'

const $ = selector => document.querySelector(selector)
const reduced = matchMedia('(prefers-reduced-motion: reduce)')
const easeOut = t => 1 - (1 - t) ** 3

function tween(duration, draw) {
  const start = performance.now()
  let frame
  function paint(now) {
    const progress = !duration || reduced.matches ? 1 : Math.max(0, Math.min(1, (now - start) / duration))
    draw(easeOut(progress))
    if (progress < 1) frame = requestAnimationFrame(paint)
  }
  paint(start)
  return () => cancelAnimationFrame(frame)
}

function compose(files) {
  const matrix = $('#matrix')
  for (let i = 0; i < 18; i++) {
    const line = document.createElement('div')
    line.className = 'line'
    line.style.setProperty('--n', i)
    for (const file of files.slice(i * 2, i * 2 + 2)) {
      const entry = document.createElement('span')
      entry.innerHTML = '<svg aria-hidden="true" viewBox="0 0 16 18" fill="none" stroke="currentColor" stroke-width="1.3"><path d="M2 1h7l5 5v11H2zM9 1v5h5M5 10h6M5 13h4"/></svg>'
      entry.append(file.name)
      if (file.name === 'score.pdf') {
        entry.className = 'picked'
        const info = document.createElement('small')
        info.textContent = formatSize(file)
        entry.append(info)
      }
      line.append(entry)
    }
    matrix.append(line)
  }
}

export async function start() {
  const files = await loadFiles()
  compose(files)
  const trigger = $('#try'), panel = $('#palette'), input = $('#q')
  const list = $('#results'), detail = $('#details'), focus = $('#focus')
  const fill = document.createElement('div')
  fill.className = 'selection'
  fill.setAttribute('aria-hidden', 'true')
  let matches = [], rows = [], current = -1, painted = 0
  let stopSlide, stopEdge, prior

  function select(index, slide = false) {
    if (!rows.length) return
    const target = Math.max(0, Math.min(rows.length - 1, index))
    if (target === current) return
    detail.hidden = true
    rows[current]?.setAttribute('aria-selected', false)
    current = target
    const row = rows[current]
    row.setAttribute('aria-selected', true)
    input.setAttribute('aria-activedescendant', row.id)
    const y = row.offsetTop
    const height = row.offsetHeight
    if (y < list.scrollTop) list.scrollTop = y
    else if (y + height > list.scrollTop + list.clientHeight) list.scrollTop = y + height - list.clientHeight

    stopSlide?.()
    const from = painted
    const duration = slide && Math.abs(from - y) <= height * 3 ? 50 : 0
    stopSlide = tween(duration, progress => {
      painted = from + (y - from) * progress
      fill.style.transform = 'translateY(' + painted + 'px)'
    })
  }

  function showDetails() {
    const file = matches[current]
    if (!file) return
    detail.textContent = file.path + '\n' + formatSize(file) + ' · Modified ' + file.modified + ' · Drive ' + file.path.slice(0, 2)
    detail.hidden = false
    const bottom = rows[current].offsetTop + rows[current].offsetHeight
    if (bottom > list.scrollTop + list.clientHeight) list.scrollTop = bottom - list.clientHeight
  }

  function render() {
    const {literal, close} = search(files, input.value)
    matches = literal.concat(close)
    current = -1
    stopSlide?.()
    list.scrollTop = 0
    detail.hidden = true
    input.removeAttribute('aria-activedescendant')
    list.replaceChildren()
    if (matches.length) list.append(fill)
    else list.innerHTML = '<p role="presentation">No matches. Try score or ext:pdf.</p>'
    rows = matches.map((file, i) => {
      if (i === literal.length) {
        const heading = document.createElement('div')
        heading.className = 'close-heading'
        heading.setAttribute('role', 'presentation')
        heading.textContent = 'Close matches'
        list.append(heading)
      }
      const row = fileRow(file, input.value)
      row.id = 'entry-' + i
      row.setAttribute('role', 'option')
      row.setAttribute('aria-selected', false)
      row.onmousedown = event => event.preventDefault()
      row.onclick = () => {
        select(i, true)
        showDetails()
        input.focus({preventScroll: true})
      }
      list.append(row)
      return row
    })
    $('#count').textContent = literal.length + ' literal' + (close.length ? ' · ' + close.length + ' close' : '')
    select(0)
  }

  function open(query) {
    $('#opening').hidden = true
    panel.hidden = false
    input.value = query
    render()
    input.focus()
    stopEdge = tween(70, progress => {
      $('.edge').style.transform = 'scaleX(' + progress + ')'
    })
  }

  function toggleFocus() {
    const entering = !prior
    if (entering) prior = {x: scrollX, y: scrollY, element: document.activeElement}
    document.body.classList.toggle('quiet', entering)
    focus.textContent = entering ? 'Exit focus' : 'Focus view'
    if (entering) input.focus({preventScroll: true})
    else {
      prior.element.focus({preventScroll: true})
      window.scrollTo(prior.x, prior.y)
      prior = null
    }
  }

  function hide() {
    if (prior) toggleFocus()
    stopEdge?.()
    stopSlide?.()
    panel.hidden = true
    $('#opening').hidden = false
    trigger.focus()
    if (location.search) history.replaceState(null, '', location.pathname)
  }

  trigger.disabled = false
  trigger.onclick = () => open('')
  $('#hide').onclick = hide
  focus.onclick = toggleFocus
  input.oninput = render
  input.onkeydown = event => {
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
    const page = Math.max(1, Math.floor(list.clientHeight / 40))
    const targets = {ArrowDown: current + 1, ArrowUp: current - 1, PageUp: current - page,
      PageDown: current + page, Home: 0, End: rows.length - 1}
    if (Object.hasOwn(targets, event.key)) {
      event.preventDefault()
      select(targets[event.key], event.key.startsWith('Arrow'))
    } else if (event.key === 'Enter') showDetails()
  }
  document.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !panel.hidden && !event.isComposing) {
      if (prior) toggleFocus()
      else hide()
    }
  })
  panel.addEventListener('keydown', event => {
    if (event.target === input || event.ctrlKey || event.altKey || event.metaKey || event.isComposing) return
    if (event.key.length === 1 && event.key !== ' ') input.focus({preventScroll: true})
  })
  panel.addEventListener('click', event => {
    if (!event.target.closest('button, output')) input.focus({preventScroll: true})
  })
  const query = new URLSearchParams(location.search).get('q')
  if (query !== null) open(query)
}
