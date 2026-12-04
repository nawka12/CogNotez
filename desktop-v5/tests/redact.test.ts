import { describe, expect, it } from 'vitest'
import { createRedactor, placeholderRe } from '../src/shared/redact'

const one = (text: string, hide: string[] = []) => {
  const r = createRedactor(hide)
  return { r, out: r.redact(text), hidden: () => r.entries().map(([, v]) => v) }
}

describe('detection', () => {
  it('hides a whole private key block, PGP and OpenSSH included', () => {
    const pem = '-----BEGIN ' + 'OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\nQyNTUxOQAAACD\n-----END OPENSSH PRIVATE KEY-----'
    const pgp = '-----BEGIN ' + 'PGP PRIVATE KEY BLOCK-----\n\nlQVYBGD\n=abcd\n-----END PGP PRIVATE KEY BLOCK-----'
    expect(one(`before\n${pem}\nafter`).out).toBe('before\n[[S1]]\nafter')
    expect(one(`x ${pgp} y`).out).toBe('x [[S1]] y')
    expect(one('-----BEGIN RSA PRIVATE KEY-----\ntruncated').out).toBe('[[S1]]')
  })

  // Prefix and rest are separate literals so secret scanners don't mistake these fakes for leaked keys.
  it.each([
    ['openai', 'sk-proj-', 'abcdEFGH1234ijklMNOP5678qrst'],
    ['anthropic', 'sk-ant-', 'api03-AbCdEfGhIjKlMnOpQrStUv_wXyZ-0123456789'],
    ['github', 'ghp_', '1234567890abcdefghijABCDEFGHIJ123456'],
    ['github pat', 'github_pat_', '11ABCDEFG0abcdefghijkl_mnopqrstuvwxyz0123456789'],
    ['gitlab', 'glpat-', 'abcdefghij0123456789'],
    ['slack', 'xoxb-', '1234567890-abcdefghijkl'],
    ['aws', 'AKIA', 'IOSFODNN7EXAMPLE'],
    ['google api', 'AIza', 'SyA1234567890abcdefghijklmnopqrstuv'],
    ['stripe', 'sk_live_', '51H8abcdefghijklmnop'],
    ['google oauth', 'ya29.', 'a0AfH6SMBabcdefghijklmnop1234'],
    ['npm', 'npm_', 'abcdefghijklmnopqrstuvwxyz0123456789'],
    ['jwt', 'eyJ', 'hbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk']
  ])('hides a %s token', (_name, prefix, rest) => {
    const token = prefix + rest
    const { out, hidden } = one(`use ${token} here`)
    expect(out).toBe('use [[S1]] here')
    expect(hidden()).toEqual([token])
  })

  it('hides the token after Bearer, not the word', () => {
    expect(one('Authorization: Bearer abc123def456ghi789').out).toBe('Authorization: Bearer [[S1]]')
    expect(one('Bearer authentication is common').out).toBe('Bearer authentication is common')
  })

  it('hides only the password in URL credentials', () => {
    const { out, hidden } = one('clone https://dzakwan:hunter2pw@git.example.com/repo.git now')
    expect(out).toBe('clone https://dzakwan:[[S1]]@git.example.com/repo.git now')
    expect(hidden()).toEqual(['hunter2pw'])
    expect(one('http://localhost:3000/a@b').out).toBe('http://localhost:3000/a@b')
  })

  it.each([
    ['DB_PASSWORD=s3cr3t pass', 'DB_PASSWORD=[[S1]]', 's3cr3t pass'],
    ['OPENAI_API_KEY="abc def",', 'OPENAI_API_KEY="[[S1]]",', 'abc def'],
    ['"api_key": "k-1 2",', '"api_key": "[[S1]]",', 'k-1 2'],
    ['**Password**: hunter2', '**Password**: [[S1]]', 'hunter2'],
    ['apiKey: abc;', 'apiKey: [[S1]];', 'abc'],
    ['Kata sandi: rahasia saya', 'Kata sandi: [[S1]]', 'rahasia saya'],
    ['sandi = `xyz`', 'sandi = `[[S1]]`', 'xyz'],
    ['recovery codes: 1111-2222', 'recovery codes: [[S1]]', '1111-2222'],
    ['seed phrase => apple pear plum', 'seed phrase => [[S1]]', 'apple pear plum'],
    ['PIN: 4821', 'PIN: [[S1]]', '4821']
  ])('hides only the value of %s', (text, out, value) => {
    const r = one(text)
    expect(r.out).toBe(out)
    expect(r.hidden()).toEqual([value])
  })

  it('labelled values are per line', () => {
    expect(one('password: a\nname: Bob\ntoken: b').out).toBe('password: [[S1]]\nname: Bob\ntoken: [[S2]]')
  })

  it('hides random-looking strings: mixed-case, hex, UUID', () => {
    for (const s of ['aB3dE5gH7jK9mN1pQ3sT5vW', '9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08', '123e4567-e89b-12d3-a456-426614174000']) {
      expect(one(`id ${s} end`).out).toBe('id [[S1]] end')
    }
    expect(one('dGhpcyBpcyBhIHRlc3QgU3RyaW5nMTI=').out).toBe('[[S1]]') // base64 padding stays with the run
  })

  it('keeps the NAME in NAME=value visible', () => {
    expect(one('OPENAI_API_KEY=sk-proj-' + 'abcdEFGH1234ijklMNOP5678qrst').out).toBe('OPENAI_API_KEY=[[S1]]')
    expect(one('BUILD_SIGNING_REF=aB3dE5gH7jK9mN1pQ3sT5vW').out).toBe('BUILD_SIGNING_REF=[[S1]]')
  })

  it('leaves plain text alone', () => {
    const prose = 'The quick brown fox jumps over the lazy dog. Internationalization and responsibilities matter.'
    const list = '- Buy milk\n- Call Anna about 2024 budget\n- Read chapter 12\n- Pass the salt'
    const url = 'see https://example.com/blog/some-very-long-article-title-2024 and some-very-long-article-title-2024'
    for (const s of [prose, list, url, 'tokenizer: BPE', 'Spinning: fast', 'Authorization needed', 'SomeVeryLongTitleCaseWordsWithoutDigits']) {
      const r = one(s)
      expect(r.out).toBe(s)
      expect(r.r.entries()).toEqual([])
    }
  })
})

describe('placeholders', () => {
  it('the same value gets the same placeholder across calls, numbered by first appearance', () => {
    const r = createRedactor()
    expect(r.redact('password: one')).toBe('password: [[S1]]')
    expect(r.redact('secret: two\nPIN: one')).toBe('secret: [[S2]]\nPIN: [[S1]]')
    expect(r.entries()).toEqual([['[[S1]]', 'one'], ['[[S2]]', 'two']])
  })

  it('hides the extra strings everywhere they occur', () => {
    const { out, hidden } = one('Ask Bob Smith. bob smith is not Bob Smith', ['Bob Smith', '', 'Ask'])
    expect(out).toBe('[[S1]] [[S2]]. bob smith is not [[S2]]')
    expect(hidden()).toEqual(['Ask', 'Bob Smith'])
  })

  it('overlapping spans merge into one placeholder', () => {
    const { out, hidden } = one('password: sk-abcdefghijklmnopqrstuvwx rest', ['abcdefghij', 'pqrstuvwx rest'])
    expect(out).toBe('password: [[S1]]')
    expect(hidden()).toEqual(['sk-abcdefghijklmnopqrstuvwx rest'])
  })

  it('restore puts originals back, tolerates drift, keeps unknown placeholders', () => {
    const r = createRedactor()
    r.redact('password: one\ntoken: two')
    expect(r.restore('a [[S1]] b [[ s2 ]] c [[S3]] d [[S 1]]')).toBe('a one b two c [[S3]] d one')
    expect(r.restore('[S1] [[S1] S1')).toBe('[S1] [[S1] S1')
  })

  it('placeholderRe is fresh each call, with the number in group 1', () => {
    expect(placeholderRe()).not.toBe(placeholderRe())
    expect('[[ S12 ]]'.match(placeholderRe())).toEqual(['[[ S12 ]]'])
    expect(/\[\[\s*S\s*(\d+)/i.exec('[[s7]]')?.[1]).toBe('7')
  })

  it('stream() holds a split placeholder back and equals restore() of the whole', () => {
    const r = createRedactor()
    r.redact('password: one\ntoken: two')
    const full = 'Here [[S1]] and [[ s2 ]], odd [ and [[ x and [[S3]] and [[S1 end [[S12]] [[S'
    for (const size of [1, 2, 3, 5, 7, full.length]) {
      const s = r.stream()
      const parts: string[] = []
      for (let i = 0; i < full.length; i += size) parts.push(s.push(full.slice(i, i + size)))
      parts.push(s.end())
      expect(parts.join('')).toBe(r.restore(full))
    }
    const s = r.stream()
    expect(s.push('ab [')).toBe('ab ')
    expect(s.push('[S')).toBe('')
    expect(s.push('1')).toBe('')
    expect(s.push(']')).toBe('')
    expect(s.push(']!')).toBe('one!')
    expect(s.end()).toBe('')
  })
})
