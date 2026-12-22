import {search, fileRow, formatSize} from './index.mjs'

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

export function start(files) {
  const trigger = $('#opening'), panel = $('#palette'), input = $('#q')
  const list = $('#results'), detail = $('#details'), focus = $('#focus')
  const fill = document.createElement('div')
  fill.className = 'selection'
  fill.setAttribute('aria-hidden', 'true')
  let matches = [], rows = [], current = -1, painted = 0, hasRenderedOnce = false
  let stopSlide, stopEdge, prior, drawnRow = 0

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
    const from = painted, origin = drawnRow
    const duration = slide && Math.abs(origin - target) <= 3 ? 50 : 0
    stopSlide = tween(duration, progress => {
      drawnRow = origin + (target - origin) * progress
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
    else list.innerHTML = files.length ? '<p role="presentation">No matches. Try another name or filter.</p>'
      : '<p role="presentation">No drives indexed. Choose Yes in Disk indexing.</p>'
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
      if (hasRenderedOnce && !reduced.matches && i < 8) {
        row.classList.add('entering')
        row.style.setProperty('--i', String(i))
      }
      row.onmousedown = event => event.preventDefault()
      row.onclick = () => {
        select(i, true)
        showDetails()
        input.focus({preventScroll: true})
      }
      list.append(row)
      return row
    })
    $('#sample').textContent = files.length + ' sample entries'
    $('#count').textContent = literal.length + ' literal' + (close.length ? ' · ' + close.length + ' close' : '')
    hasRenderedOnce = true
    select(0)
  }

  function open(query, jump = true) {
    $('#opening').hidden = true
    panel.hidden = false
    input.value = query
    render()
    if (jump) {
      history.replaceState(null, '', location.pathname + location.search + '#try')
      $('#try').scrollIntoView({behavior: reduced.matches ? 'instant' : 'smooth'})
      input.focus({preventScroll: true})
      input.select()
    }
    stopEdge?.()
    stopEdge = tween(70, progress => {
      $('.edge').style.transform = 'scaleX(' + progress + ')'
    })
  }

  function toggleFocus() {
    const entering = !prior
    if (entering) prior = {x: scrollX, y: scrollY, element: document.activeElement}
    for (const el of document.querySelectorAll('.bar, main > :not(#try), .hero-stage > :not(.mount)')) el.inert = entering
    document.body.classList.toggle('quiet', entering)
    focus.setAttribute('aria-pressed', entering)
    focus.textContent = entering ? 'Exit focus' : 'Focus view'
    if (entering) input.focus({preventScroll: true})
    else {
      prior.element.focus({preventScroll: true})
      window.scrollTo({left: prior.x, top: prior.y, behavior: 'instant'})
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

  }

  trigger.onclick = $('#shortcut').onclick = () => open(input.value)
  $('#hide').onclick = hide
  focus.onclick = toggleFocus
  input.oninput = () => {
    render()
    const lamp = $('#gate')
    lamp.classList.remove('flash')
    if (!reduced.matches) {
      void lamp.offsetWidth
      lamp.classList.add('flash')
    }
  }
  input.onkeydown = event => {
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return
    const page = Math.max(1, Math.floor(list.clientHeight / 48))
    const targets = {ArrowDown: current + 1, ArrowUp: current - 1, PageUp: current - page,
      PageDown: current + page, Home: 0, End: rows.length - 1}
    if (Object.hasOwn(targets, event.key)) {
      event.preventDefault()
      select(targets[event.key], true)
    } else if (event.key === 'Enter') showDetails()
  }
  document.addEventListener('keydown', event => {
    if (event.isComposing || $('#viewer').open) return
    if (event.code === 'Space' && event.altKey && event.ctrlKey) {
      event.preventDefault()
      if (prior) toggleFocus()
      open(input.value)
    }
    if (event.key === 'Escape' && !panel.hidden && (prior || panel.contains(event.target))) {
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
  open(query ?? input.value, false)
  return {
    open,
    setFiles(next) {
      files = next
      if (!panel.hidden) render()
    }
  }
}
