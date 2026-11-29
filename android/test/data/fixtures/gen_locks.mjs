// Regenerates locks.json with desktop-v5's own notecrypto: node gen_locks.mjs > locks.json
// v4 is built the way desktop/src/js/encryption.js builds it (as in desktop-v5/tests/locks.test.ts).
import { createCipheriv, pbkdf2Sync, randomBytes } from 'node:crypto'
import { fileURLToPath } from 'node:url'
import { dirname, join } from 'node:path'

const root = join(dirname(fileURLToPath(import.meta.url)), '../../../../desktop-v5/src/main/crypto/notecrypto.ts')
const { deriveKey, newSalt, openWithPassword, sealV5 } = await import(root)

const password = 'correct horse battery'
const v4Content = 'hello v4 ✓ ![x](cognotez-media://abc123def456)'
const iter = 10000
const iv = randomBytes(12)
const salt = randomBytes(16)
const key = pbkdf2Sync(password, salt, iter, 32, 'sha256')
const c = createCipheriv('aes-256-gcm', key, iv)
const ct = Buffer.concat([c.update(Buffer.from(JSON.stringify({ content: v4Content }), 'utf8')), c.final()])
const v4 = JSON.stringify({
  v: 1, alg: 'AES-256-GCM', kdf: 'PBKDF2-SHA256', iter,
  salt: salt.toString('base64'), iv: iv.toString('base64'), ct: ct.toString('base64'), tag: c.getAuthTag().toString('base64')
})

const v5Id = 'note-id-aaaa-0001'
const v5Body = 'v5 body ✓ with "quotes" and \n newlines'
const v5Iter = 100000
const v5Salt = newSalt()
const v5Key = await deriveKey(password, v5Salt, v5Iter)
const v5 = sealV5(v5Id, v5Body, v5Key, v5Salt, v5Iter).toString('utf8')

// self-check with desktop's reader
if ((await openWithPassword(Buffer.from(v4), 'v4', 'x', password)).text !== v4Content) throw new Error('v4')
if ((await openWithPassword(Buffer.from(v5), 'v5', v5Id, password)).text !== v5Body) throw new Error('v5')

console.log(JSON.stringify({ password, v4: { cipher: v4, content: v4Content }, v5: { id: v5Id, cipher: v5, body: v5Body } }, null, 2))
