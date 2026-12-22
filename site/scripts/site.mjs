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
  const targets = [...document.querySelectorAll('[data-reveal], .chapter')]
  const show = el => { el.classList.remove('waiting'); el.classList.add('in-view') }
  if (motion.matches || !('IntersectionObserver' in window)) {
    for (const item of targets) show(item)
    return
  }
  const observer = new IntersectionObserver(entries => {
    for (const entry of entries) {
      if (!entry.isIntersecting) continue
      show(entry.target)
      observer.unobserve(entry.target)
    }
  }, {rootMargin: '0px 0px 40px'})
  for (const item of targets) {
    if (item.getBoundingClientRect().top < innerHeight) {
      show(item)
      continue
    }
    item.classList.add('waiting')
    item.addEventListener('focusin', () => show(item), {once: true})
    observer.observe(item)
  }
  const sweep = () => {
    for (const item of targets) {
      if (item.classList.contains('waiting') && item.getBoundingClientRect().top <= innerHeight + 60) {
        show(item)
        observer.unobserve(item)
      }
    }
  }
  window.addEventListener('scroll', sweep, {passive: true})
}

if (document.getElementById('try')) {
  const nav = [...links.querySelectorAll('a[href^="#"]')]
  function current() {
    const active = nav.findLast(a => document.querySelector(a.hash)?.getBoundingClientRect().top <= innerHeight * .35)
    for (const a of nav) {
      if (a === active) a.setAttribute('aria-current', 'location')
      else a.removeAttribute('aria-current')
    }
  }
  window.addEventListener('scroll', current, {passive: true})
  current()
  try {
    const [data, palette, themes, install] = await Promise.all(
      ['index', 'try', 'search', 'install'].map(name => import('./' + name + '.mjs')))
    const files = await data.loadFiles()
    const live = palette.start(files)
    themes.start(files, query => live.open(query, false))
    install.start(files, live.setFiles)
    reveal()
  } catch (error) {
    document.querySelector('#error').hidden = false
    console.error(error)
  }
}
