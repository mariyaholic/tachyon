import {fileRow, search} from './index.mjs'

export function start(files, open) {
  const $ = id => document.getElementById(id)
  const buttons = [...$('families').children]
  const viewer = $('viewer')
  const previewDark = $('preview')
  const previewLight = $('preview-light')
  const reduced = matchMedia('(prefers-reduced-motion: reduce)')
  let current = 1, face = 'dark', initialized = false
  const {literal} = search(files, 'score')

  function fill(frame, familyId, targetFace) {
    frame.dataset.family = familyId
    frame.dataset.face = targetFace
    frame.innerHTML = '<header class="line">score <small>5 literal</small></header>'
    frame.append(...literal.map(file => fileRow(file, 'score')))
  }

  function render() {
    const selected = buttons[current]
    const family = selected.querySelector('strong').textContent
    buttons.forEach(button => button.setAttribute('aria-pressed', button === selected))
    for (const side of ['dark', 'light']) $(side).setAttribute('aria-pressed', side === face)
    $('family').textContent = family
    $('viewer-name').textContent = family + ' / ' + face + ' · 150%'

    fill(previewDark, selected.value, 'dark')
    fill(previewLight, selected.value, 'light')
    fill($('enlarged'), selected.value, face)

    if (initialized && !reduced.matches) {
      for (const p of [previewDark, previewLight]) {
        p.classList.remove('swapping')
        void p.offsetWidth
        p.classList.add('swapping')
      }
    }
    initialized = true
  }
  function step(delta) {
    current = (current + delta + buttons.length) % buttons.length
    render()
  }
  buttons.forEach((button, index) => {
    button.onclick = () => { current = index; render() }
  })
  for (const side of ['dark', 'light']) $(side).onclick = () => { face = side; render() }
  previewDark.onclick = () => { face = 'dark'; render(); viewer.showModal() }
  previewLight.onclick = () => { face = 'light'; render(); viewer.showModal() }
  $('zoom').onclick = () => viewer.showModal()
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
