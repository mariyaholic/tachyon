const root = document.documentElement
const theme = document.querySelector('#theme')
const menu = document.querySelector('#menu')
const links = document.querySelector('#routes')
function setTheme(light) {
  root.dataset.theme = light ? 'light' : 'dark'
  theme.querySelector('span').textContent = light ? 'Dark' : 'Light'
  theme.setAttribute('aria-label', 'Switch to ' + theme.textContent.trim().toLowerCase() + ' theme')
}
try { setTheme(localStorage.getItem('tachyon-face') === 'light') }
catch { setTheme(false) }
theme.onclick = () => {
  setTheme(root.dataset.theme !== 'light')
  try { localStorage.setItem('tachyon-face', root.dataset.theme) } catch {}
}

function toggleMenu(open) {
  menu.setAttribute('aria-expanded', open)
  links.classList.toggle('open', open)
}
menu.onclick = () => toggleMenu(!links.classList.contains('open'))
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && links.classList.contains('open')) {
    event.stopImmediatePropagation()
    toggleMenu(false)
    menu.focus()
  }
})
for (const type of ['click', 'focusin']) document.addEventListener(type, event => {
  if (!links.contains(event.target) && !menu.contains(event.target)) toggleMenu(false)
})
matchMedia('(max-width: 760px)').addEventListener('change', () => toggleMenu(false))


links.addEventListener('click', () => toggleMenu(false))

const motion = matchMedia('(prefers-reduced-motion: reduce)')
function reveal() {
  if (motion.matches || !('IntersectionObserver' in window)) return
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue
      entry.target.classList.remove('waiting')
      observer.unobserve(entry.target)
    }
  }, {rootMargin: '0px 0px 40px'})
  for (const item of document.querySelectorAll('[data-reveal]')) {
    if (item.getBoundingClientRect().top < innerHeight) continue
    item.classList.add('waiting')
    item.addEventListener('focusin', () => item.classList.remove('waiting'), {once: true})
    observer.observe(item)
  }
}

function stream() {
  const button = document.getElementById('stream')
  const copy = document.querySelector('.events').cloneNode(true)
  copy.setAttribute('aria-hidden', 'true')
  document.querySelector('.lane').append(copy)
  let paused = false
  function sync() {
    button.hidden = motion.matches
    document.body.classList.toggle('paused', paused || motion.matches)
    button.textContent = paused ? '▶ Resume' : 'Ⅱ Pause'
    button.setAttribute('aria-label', (paused ? 'Resume' : 'Pause') + ' sample journal stream')
  }
  button.onclick = () => { paused = !paused; sync() }
  motion.addEventListener('change', sync)
  sync()
}

if (document.getElementById('try')) {
  const nav = [...links.querySelectorAll('a[href^="#"]')]
  function current() {
    const active = nav.findLast(a => document.querySelector(a.hash).getBoundingClientRect().top <= innerHeight * .35)
    for (const a of nav) {
      if (a === active) a.setAttribute('aria-current', 'location')
      else a.removeAttribute('aria-current')
    }
  }
  window.addEventListener('scroll', current, {passive: true})
  current()
  stream()
  try {
    const [data, palette, trace, themes, install] = await Promise.all(
      ['index', 'try', 'trace', 'search', 'install'].map(name => import('./' + name + '.mjs')))
    const [files, recording] = await Promise.all([data.loadFiles(), data.loadJSON('../assets/fixtures/trace.json')])
    const live = palette.start(files)
    trace.start(files, recording)
    themes.start(files, live.open)
    install.start(files, live.setFiles)
    reveal()
  } catch (error) {
    document.querySelector('#error').hidden = false
    console.error(error)
  }
}
