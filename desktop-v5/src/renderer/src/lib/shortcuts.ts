const MAC: Record<string, string> = { shift: '⇧', alt: '⌥', option: '⌥', ctrl: '⌃', control: '⌃', cmd: '⌘', command: '⌘', cmdorctrl: '⌘', commandorcontrol: '⌘' }
const OTHER: Record<string, string> = { shift: 'Shift', alt: 'Alt', option: 'Alt', ctrl: 'Ctrl', control: 'Ctrl', cmd: 'Cmd', command: 'Cmd', cmdorctrl: 'Ctrl', commandorcontrol: 'Ctrl' }
const NAMED: Record<string, string> = { enter: '↵', return: '↵', escape: 'Esc', esc: 'Esc' }

/** An Electron accelerator ('CmdOrCtrl+Shift+M') as the key caps to show: ['Ctrl', 'Shift', 'M'], or ['⌘', '⇧', 'M'] on macOS. */
export function keyCaps(accelerator: string, mac: boolean): string[] {
  return accelerator.split('+').map((k) => {
    const name = k.toLowerCase()
    return (mac ? MAC : OTHER)[name] ?? NAMED[name] ?? k
  })
}
