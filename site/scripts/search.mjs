import {loadFiles, fileRow, search} from './index.mjs'

export async function start() {
  const preview = document.querySelector('[data-family]')
  const buttons = document.querySelectorAll('#families button')
  for (const button of buttons) {
    button.onclick = () => {
      preview.dataset.family = button.textContent
      document.querySelector('#setting').textContent = 'theme_family = "' + preview.dataset.family + '"'
      for (const item of buttons) item.setAttribute('aria-pressed', item === button)
    }
  }
  const {literal} = search(await loadFiles(), 'score')
  document.querySelector('#preview').replaceChildren(...literal.map(file => fileRow(file, 'score')))
}
