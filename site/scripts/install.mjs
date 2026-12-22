import {loadFiles} from './index.mjs'

export async function start() {
  const snippet = document.querySelector('#snippet')
  const copied = document.querySelector('#copied')
  document.querySelector('#copy').onclick = async () => {
    try {
      await navigator.clipboard.writeText(snippet.textContent)
      copied.textContent = 'Copied'
    } catch {
      const selection = window.getSelection()
      selection.selectAllChildren(snippet)
      copied.textContent = 'Text selected. Press Ctrl+C to copy.'
    }
  }

  const files = (await loadFiles()).filter(file => file.kind === 'file' && !file.hidden)
  const choices = {C: 'yes'}
  const always = document.querySelector('#always')
  let auto = false
  function render() {
    always.setAttribute('aria-pressed', auto)
    for (const button of document.querySelectorAll('#drives button')) {
      const drive = button.parentNode.dataset.drive
      button.setAttribute('aria-pressed', choices[drive] === button.value)
    }
    const settings = ['auto_index_new_disks = ' + auto, '', '[disks]']
    for (const drive of Object.keys(choices).sort()) {
      settings.push(drive + ' = "' + choices[drive] + '"')
    }
    document.querySelector('#toml').textContent = settings.join('\n')
    const count = files.filter(file => (choices[file.path[0]] ?? (auto ? 'yes' : 'no')) === 'yes').length
    document.querySelector('#scope').textContent = count + ' of ' + files.length + ' visible sample files searchable'
  }
  for (const drive of ['C', 'D', 'E']) {
    const row = document.createElement('div')
    row.className = 'controls'
    row.dataset.drive = drive
    row.setAttribute('role', 'group')
    row.setAttribute('aria-label', 'Drive ' + drive)
    row.innerHTML = '<strong>' + drive + ':</strong>'
    for (const choice of ['Yes', 'No', 'Later']) {
      const button = document.createElement('button')
      button.textContent = choice
      button.value = choice.toLowerCase()
      button.onclick = () => {
        choices[drive] = button.value
        render()
      }
      row.append(button)
    }
    document.querySelector('#drives').append(row)
  }
  always.onclick = () => {
    auto = !auto
    render()
  }
  render()
}
