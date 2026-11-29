import type { MediaRef } from '../../../shared/api'

/** The Markdown (or HTML, for video and audio) that embeds one stored file. */
export function mediaMarkup(ref: MediaRef): string {
  if (ref.mime.startsWith('video/')) return `<video controls src="${ref.url}"></video>`
  if (ref.mime.startsWith('audio/')) return `<audio controls src="${ref.url}"></audio>`
  return `![](${ref.url})`
}

/** Each embed is its own paragraph, so live preview never folds neighbouring text into it. `before` is the text just before the cursor. */
export function mediaBlock(refs: MediaRef[], before: string): string {
  const lead = before === '' || before.endsWith('\n\n') ? '' : before.endsWith('\n') ? '\n' : '\n\n'
  return `${lead}${refs.map(mediaMarkup).join('\n\n')}\n\n`
}
