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
matchMedia('(max-width: 700px)').addEventListener('change', () => toggleMenu(false))

const page = document.body.dataset.page
if (page) {
  try {
    const module = await import('./' + page + '.mjs')
    await module.start()
  } catch (error) {
    document.querySelector('#error').hidden = false
    console.error(error)
  }
}
