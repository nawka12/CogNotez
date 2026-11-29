import { describe, expect, it } from 'vitest'
import { mediaBlock, mediaMarkup } from '../../src/renderer/src/lib/media'

const ref = (mime: string) => ({ hash: 'h', url: 'cognotez-media://h', mime })

describe('media markup', () => {
  it('picks image, video or audio by mime', () => {
    expect(mediaMarkup(ref('image/png'))).toBe('![](cognotez-media://h)')
    expect(mediaMarkup(ref('image/svg+xml'))).toBe('![](cognotez-media://h)')
    expect(mediaMarkup(ref('video/webm'))).toBe('<video controls src="cognotez-media://h"></video>')
    expect(mediaMarkup(ref('audio/mpeg'))).toBe('<audio controls src="cognotez-media://h"></audio>')
  })
  it('keeps every embed in its own paragraph', () => {
    const refs = [ref('image/png'), ref('audio/ogg')]
    const body = '![](cognotez-media://h)\n\n<audio controls src="cognotez-media://h"></audio>\n\n'
    expect(mediaBlock(refs, '')).toBe(body)
    expect(mediaBlock(refs, 'x\n\n')).toBe(body)
    expect(mediaBlock(refs, 'ab\n')).toBe('\n' + body)
    expect(mediaBlock(refs, 'ab')).toBe('\n\n' + body)
  })
})
