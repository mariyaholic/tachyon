export async function loadJSON(relative) {
  const response = await fetch(new URL(relative, import.meta.url))
  if (!response.ok) throw new Error(relative)
  return response.json()
}

function localDay() {
  const now = new Date()
  return new Date(now - now.getTimezoneOffset() * 60000).toISOString().slice(0, 10)
}

export async function loadFiles() {
  const entries = await loadJSON('../assets/fixtures/sample-files.json')
  return entries.map(file => {
    const split = file.path.lastIndexOf('\\') + 1
    return {
      ...file,
      name: file.path.slice(split),
      folder: file.path.slice(0, split),
      modified: file.modified === 'today' ? localDay() : file.modified
    }
  })
}

const fold = value => value.normalize('NFKD').replace(/\p{M}/gu, '').toLowerCase().replaceAll('/', '\\')

function bytes(value) {
  const parts = value?.match(/^(\d+)(b|kb|mb|gb)?$/)
  if (!parts) return NaN
  return Number(parts[1]) * 1024 ** ['b', 'kb', 'mb', 'gb'].indexOf(parts[2] || 'b')
}

function sizeFilter(spec) {
  const op = spec.match(/^[<>]/)?.[0]
  const [left, right = left] = spec.replace(/^[<>]/, '').split('..')
  const min = bytes(left), max = bytes(right)
  if (!Number.isFinite(min + max)) return
  return file => file.bytes !== null && (op === '>' ? file.bytes > min
    : op === '<' ? file.bytes < min : file.bytes >= min && file.bytes <= max)
}

// Bounded Levenshtein distance for the short sample names.
function nearby(a, b) {
  const limit = a.length < 4 ? 0 : a.length <= 7 ? 1 : 2
  if (!limit || Math.abs(a.length - b.length) > limit) return false
  let row = Array.from({length: b.length + 1}, (_, i) => i)
  for (let i = 0; i < a.length; i++) {
    const next = [i + 1]
    for (let j = 0; j < b.length; j++) {
      next.push(Math.min(next[j] + 1, row[j + 1] + 1, row[j] + Number(a[i] !== b[j])))
    }
    row = next
  }
  return row[b.length] <= limit
}

function similar(name, term) {
  const tokens = name.replace(/\.[^.]+$/, '').split(/[^a-z0-9]+/).filter(Boolean)
  return (term.length >= 2 && tokens.map(part => part[0]).join('') === term)
    || tokens.some(part => {
      if (nearby(term, part)) return true
      if (term.length < 3 || term.length * 2 < part.length || term[0] !== part[0]) return false
      let matched = 0
      for (const letter of part) if (term[matched] === letter) matched++
      return matched === term.length
    })
}

export function search(files, query) {
  const filters = [], words = []
  let showHidden = false
  for (const term of fold(query).match(/-?"[^"]*"?|\S+/g) || []) {
    const [key, value] = term.split(':')
    const size = key === 'size' && value && sizeFilter(value)
    if (term === 'hidden:yes') showHidden = true
    else if (term.startsWith('-') && term.length > 1) {
      filters.push((file, name) => !name.includes(term.slice(1).replaceAll('"', '')))
    } else if (term.startsWith('"')) {
      filters.push((file, name) => name.includes(term.replaceAll('"', '')))
    } else if (key === 'ext' && value) {
      filters.push((file, name) => file.kind === 'file' && value.split(';').includes(name.split('.').pop()))
    } else if (/^kind:(file|dir)$/.test(term)) filters.push(file => file.kind === value)
    else if (size) filters.push(size)
    else if (/^dm:(today|\d{4}(-\d\d){0,2})$/.test(term)) {
      const date = value === 'today' ? localDay() : value
      filters.push(file => file.modified.startsWith(date))
    } else if (term.includes('\\')) filters.push(file => fold(file.path).includes(term))
    else words.push(term)
  }

  const literal = [], candidates = []
  for (const file of files) {
    if (file.hidden && !showHidden) continue
    const name = fold(file.name)
    if (!filters.every(filter => filter(file, name))) continue
    if (words.every(word => name.includes(word))) literal.push(file)
    else candidates.push(file)
  }
  const rank = file => {
    const name = fold(file.name)
    if (!words.length) return 0
    const extension = words.length > 1 && name.endsWith('.' + words.at(-1))
    return Number(!extension) * 4 + (name === words[0] ? 0 : name.startsWith(words[0]) ? 1 : 2)
  }
  literal.sort((a, b) => rank(a) - rank(b) || b.modified.localeCompare(a.modified))
  const close = []
  if (literal.length < 5 && words.length) {
    for (const file of candidates) {
      const name = fold(file.name), folder = fold(file.folder)
      const hits = words.map(word => name.includes(word) || similar(name, word))
      if (hits.some(Boolean) && words.every((word, i) => hits[i] || folder.includes(word))) close.push(file)
      if (close.length === 8) break
    }
  }
  return {literal, close}
}

export function formatSize(file) {
  if (file.kind === 'dir') return 'Folder'
  if (file.bytes < 1024) return file.bytes + ' B'
  const unit = Math.min(3, Math.floor(Math.log2(file.bytes) / 10))
  return Number((file.bytes / 1024 ** unit).toFixed(1)) + ' ' + ['B', 'KB', 'MB', 'GB'][unit]
}

export function fileRow(file, query) {
  const row = document.createElement('div')
  row.className = 'file-row'
  row.innerHTML = '<div><div class="filename"></div><small></small></div><span></span><time></time>'
  const label = row.querySelector('.filename')
  const word = query.replaceAll('"', '').trim().split(/\s/)[0]
  const offset = fold(file.name).indexOf(fold(word))
  if (word && offset >= 0) {
    const mark = document.createElement('mark')
    mark.textContent = file.name.slice(offset, offset + word.length)
    label.append(file.name.slice(0, offset), mark, file.name.slice(offset + word.length))
  } else label.textContent = file.name
  row.querySelector('small').textContent = file.folder
  row.querySelector('span').textContent = formatSize(file)
  row.querySelector('time').textContent = file.modified
  return row
}
