import {formatSize} from './index.mjs'

export function start(files, setFiles) {
  const $ = id => document.getElementById(id)
  const choices = {C:'yes', D:'yes', E:'yes'}
  const always = $('always')
  let auto = false

  function render() {
    always.setAttribute('aria-checked', auto)
    const settings = ['auto_index_new_disks = ' + auto, '', '[disks]']
    for (const bay of $('drives').children) {
      const drive = bay.dataset.drive, choice = choices[drive]
      bay.dataset.state = choice
      for (const button of bay.querySelectorAll('button')) {
        button.setAttribute('aria-pressed', button.value === choice)
      }
      settings.push(drive + ' = "' + choice + '"')
    }
    $('toml').textContent = settings.join('\n')
    const included = files.filter(file => choices[file.path[0]] === 'yes')
    const visible = included.filter(file => !file.hidden && file.kind === 'file').length
    $('scope').textContent = included.length + ' / ' + files.length + ' sample entries · ' + visible + ' visible files'
    setFiles(included)
  }
  for (const [drive, name] of Object.entries({C:'System', D:'Media', E:'Archive'})) {
    const entries = files.filter(file => file.path[0] === drive)
    const bytes = entries.reduce((sum, file) => sum + file.bytes, 0)
    const bay = document.createElement('div')
    bay.dataset.drive = drive
    bay.className = 'bay'
    bay.innerHTML = '<i class="led"></i><div><strong>' + drive + ': ' + name + '</strong><small>'
      + entries.length + ' entries · ' + formatSize({bytes}) + '</small></div><i class="vents"></i>'
      + '<div class="rocker" role="group" aria-label="Index ' + drive + ': ' + name + '"></div>'
    for (const choice of ['Yes', 'No', 'Later']) {
      const button = document.createElement('button')
      button.textContent = choice
      button.value = choice.toLowerCase()
      button.onclick = () => { choices[drive] = button.value; render() }
      bay.lastElementChild.append(button)
    }
    $('drives').append(bay)
  }
  always.onclick = () => { auto = !auto; render() }
  render()

  const cmdList = $('integration-cmds')
  const cmdMap = {}
  function syncCmds() {
    if (cmdList) cmdList.replaceChildren(...Object.values(cmdMap).map(text => {
      const code = document.createElement('code')
      code.textContent = text
      return code
    }))
  }
  for (const button of document.querySelectorAll('#integrations button')) {
    const name = button.textContent
    function toggle(on) {
      button.setAttribute('aria-checked', on)
      cmdMap[name] = 'tachyon integration ' + name + (on ? ' enable' : ' disable')
      syncCmds()
    }
    button.onclick = () => toggle(button.getAttribute('aria-checked') !== 'true')
    toggle(false)
  }

  for (const button of document.querySelectorAll('[data-copy]')) {
    const source = $(button.dataset.copy), original = button.textContent
    let timer
    button.onclick = async () => {
      clearTimeout(timer)
      try {
        await navigator.clipboard.writeText(source.textContent)
        button.textContent = 'Copied'
      } catch {
        window.getSelection().selectAllChildren(source)
        button.textContent = 'Press Ctrl+C'
      }
      timer = setTimeout(() => { button.textContent = original }, 2200)
    }
  }
}
