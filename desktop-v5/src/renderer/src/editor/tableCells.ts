// Markdown table cells as text, for editing one cell in place. By text, not the syntax tree: the tree skips empty cells.

/** A cell of a row line: `start`..`end` lies between its pipes, `from`..`to` is its content without the spaces around it. */
export interface Cell {
  start: number
  end: number
  from: number
  to: number
}

/** Splits a table row on unescaped pipes (GFM escapes them inside code spans too). Outer pipes are optional. */
export function splitRow(line: string): Cell[] {
  const pipes: number[] = []
  for (let i = 0; i < line.length; i++) {
    if (line[i] === '\\') i++
    else if (line[i] === '|') pipes.push(i)
  }
  const bounds = pipes[0] === line.length - line.trimStart().length ? [...pipes] : [-1, ...pipes]
  if (bounds.length < 2 || bounds[bounds.length - 1] !== line.trimEnd().length - 1) bounds.push(line.length)
  const out: Cell[] = []
  for (let i = 0; i + 1 < bounds.length; i++) {
    const start = bounds[i] + 1
    const end = bounds[i + 1]
    const seg = line.slice(start, end)
    const from = start + seg.length - seg.trimStart().length
    const to = end - (seg.length - seg.trimEnd().length)
    out.push(from <= to ? { start, end, from, to } : { start, end, from: Math.min(start + 1, end), to: Math.min(start + 1, end) })
  }
  return out
}

/** `\|` shows as `|`, as the renderer reads it. */
export const unescapeCell = (s: string): string => s.replace(/\\\|/g, '|')

/** Every pipe ends up behind an odd number of backslashes, so it can never split the cell. */
export const escapeCell = (s: string): string => s.replace(/(\\*)\|/g, (_, b: string) => `${b}${b.length % 2 ? '\\' : ''}\\|`)

/** Rows and columns: a different shape means the table was restructured. */
export function tableShape(src: string): string {
  const lines = src.split('\n')
  return `${lines.length}x${splitRow(lines[0]).length}`
}

/** The edit (offsets into `line`) that makes cell `col` read `value`, or null if it already does. */
export function writeCell(line: string, col: number, value: string): { from: number; to: number; insert: string } | null {
  const cells = splitRow(line)
  const v = escapeCell(value)
  const c = cells[col]
  if (c) {
    if (line.slice(c.from, c.to) === v) return null
    // An empty cell may be `||`: give the text its spaces.
    return c.from < c.to || !v ? { from: c.from, to: c.to, insert: v } : { from: c.start, to: c.end, insert: ` ${v} ` }
  }
  if (!v) return null
  // A short row: add the missing cells.
  const last = cells[cells.length - 1]
  const piped = !!last && line[last.end] === '|'
  const parts = [...Array<string>(col - cells.length).fill(''), v]
  const insert = parts.map((p) => (piped ? (p ? ` ${p} |` : ' |') : p ? ` | ${p}` : ' |')).join('')
  const at = piped ? last.end + 1 : line.length
  return { from: at, to: at, insert }
}
