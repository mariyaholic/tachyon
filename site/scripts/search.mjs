import {fileRow, search} from './index.mjs'

export function start(files, open) {
  const $ = id => document.getElementById(id)
  const buttons = [...$('families').children]
  const viewer = $('viewer')
  let current = 1, face = 'dark'
  const {literal} = search(files, 'score')

  function render() {
    const selected = buttons[current]
    const family = selected.querySelector('strong').textContent
    buttons.forEach(button => button.setAttribute('aria-pressed', button === selected))
    for (const side of ['dark', 'light']) $(side).setAttribute('aria-pressed', side === face)
    $('family').textContent = family
    $('viewer-name').textContent = family + ' / ' + face + ' · 150%'
    for (const frame of [$('preview'), $('enlarged')]) {
      frame.dataset.family = selected.value
      frame.dataset.face = face
      frame.innerHTML = '<header class="line">score <small>5 literal</small></header>'
      frame.append(...literal.map(file => fileRow(file, 'score')))
    }
  }
  function step(delta) {
    current = (current + delta + buttons.length) % buttons.length
    render()
  }
  buttons.forEach((button, index) => {
    button.onclick = () => { current = index; render() }
  })
  for (const side of ['dark', 'light']) $(side).onclick = () => { face = side; render() }
  $('preview').onclick = $('zoom').onclick = () => viewer.showModal()
  $('prev').onclick = () => step(-1)
  $('next').onclick = () => step(1)
  $('close').onclick = () => viewer.close()
  viewer.onkeydown = event => {
    if (event.key === 'ArrowRight' || event.key === 'ArrowLeft') {
      event.preventDefault()
      step(event.key === 'ArrowRight' ? 1 : -1)
    }
  }
  for (const chip of $('chips').children) chip.onclick = () => open(chip.querySelector('code').textContent)
  render()
}
