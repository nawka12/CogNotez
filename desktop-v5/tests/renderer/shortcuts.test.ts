import { describe, expect, it } from 'vitest'
import { keyCaps } from '../../src/renderer/src/lib/shortcuts'

describe('keyCaps', () => {
  it('shows CmdOrCtrl as Ctrl, or ⌘ on macOS', () => {
    expect(keyCaps('CmdOrCtrl+N', false)).toEqual(['Ctrl', 'N'])
    expect(keyCaps('CmdOrCtrl+N', true)).toEqual(['⌘', 'N'])
  })
  it('handles modifiers, a comma key and bare function keys', () => {
    expect(keyCaps('CmdOrCtrl+Shift+M', false)).toEqual(['Ctrl', 'Shift', 'M'])
    expect(keyCaps('CmdOrCtrl+Shift+M', true)).toEqual(['⌘', '⇧', 'M'])
    expect(keyCaps('Cmd+Alt+F', true)).toEqual(['⌘', '⌥', 'F'])
    expect(keyCaps('CmdOrCtrl+,', false)).toEqual(['Ctrl', ','])
    expect(keyCaps('F1', false)).toEqual(['F1'])
  })
  it('names Enter and Escape the way the app already does', () => {
    expect(keyCaps('CmdOrCtrl+Enter', false)).toEqual(['Ctrl', '↵'])
    expect(keyCaps('Escape', true)).toEqual(['Esc'])
  })
})
