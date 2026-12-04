import { describe, expect, it } from 'vitest'
import { escapeCell, splitRow, tableShape, unescapeCell, writeCell } from '../../src/renderer/src/editor/tableCells'

const contents = (line: string): string[] => splitRow(line).map((c) => line.slice(c.from, c.to))
const apply = (line: string, col: number, v: string): string => {
  const c = writeCell(line, col, v)
  return c ? line.slice(0, c.from) + c.insert + line.slice(c.to) : line
}

describe('table cells', () => {
  it('split on unescaped pipes, outer pipes optional', () => {
    expect(contents('| a | b |')).toEqual(['a', 'b'])
    expect(contents('a | b')).toEqual(['a', 'b'])
    expect(contents('| a | b')).toEqual(['a', 'b'])
    expect(contents('a | b |  ')).toEqual(['a', 'b'])
    expect(contents('| x \\| y | `q \\| r` |')).toEqual(['x \\| y', '`q \\| r`'])
    expect(contents('| a ||  | d |')).toEqual(['a', '', '', 'd'])
    expect(contents('| [l](https://x.y/a?b=c) | **b** |')).toEqual(['[l](https://x.y/a?b=c)', '**b**'])
  })
  it('escape and unescape pipes so they never split a cell', () => {
    expect(escapeCell('a | b')).toBe('a \\| b')
    expect(unescapeCell('a \\| b')).toBe('a | b')
    for (const s of ['x \\\\\\| y', 'a \\| b', 'plain']) expect(escapeCell(unescapeCell(s))).toBe(s)
    // A typed backslash before a pipe still leaves the pipe escaped.
    expect(contents(`| ${escapeCell('a\\|b')} | c |`)).toHaveLength(2)
  })
  it('write a cell, keeping the row a valid table row', () => {
    expect(apply('| a | b |', 1, 'B|2')).toBe('| a | B\\|2 |')
    expect(apply('| a | b |', 0, '')).toBe('|  | b |')
    expect(apply('|  | b |', 0, 'x')).toBe('| x | b |')
    expect(apply('| a || c |', 1, 'x')).toBe('| a | x | c |')
    expect(apply('| a |', 2, 'x')).toBe('| a | | x |')
    expect(apply('a | b', 3, 'x')).toBe('a | b | | x')
    expect(writeCell('| a | b |', 1, 'b')).toBeNull()
    expect(writeCell('| a |', 3, '')).toBeNull()
    for (const [line, col] of [['| a |', 2], ['a | b', 3], ['| a || c |', 1]] as const) expect(contents(apply(line, col, 'x'))[col]).toBe('x')
  })
  it('shape: rows and header columns', () => {
    expect(tableShape('| a | b |\n| - | - |\n| 1 | 2 |')).toBe('3x2')
  })
})
