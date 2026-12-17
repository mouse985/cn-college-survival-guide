export function diffLines(before: string, after: string, _options?: unknown) {
  const a = String(before ?? '').split('\n')
  const b = String(after ?? '').split('\n')
  const parts: { value: string; added?: boolean; removed?: boolean }[] = []
  const max = Math.max(a.length, b.length)
  for (let i = 0; i < max; i++) {
    if (a[i] === b[i]) { if (a[i] !== undefined) parts.push({ value: a[i] + '\n' }) }
    else {
      if (a[i] !== undefined) parts.push({ value: a[i] + '\n', removed: true })
      if (b[i] !== undefined) parts.push({ value: b[i] + '\n', added: true })
    }
  }
  return parts
}
