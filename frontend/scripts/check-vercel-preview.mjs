import { readFile, access } from 'node:fs/promises'
import path from 'node:path'

const dist = path.resolve('dist')
const html = await readFile(path.join(dist, 'index.html'), 'utf8')
const assets = [...html.matchAll(/(?:src|href)="([^"]+)"/g)]
  .map((match) => match[1])
  .filter((asset) => asset.startsWith('/assets/'))

if (html.includes('/CRAI/')) {
  throw new Error('Vercel build contains the GitHub Pages /CRAI/ base path.')
}
if (assets.length === 0) {
  throw new Error('Vercel build does not reference any root-relative /assets/ files.')
}

for (const asset of assets) {
  const file = path.resolve(dist, asset.slice(1))
  if (!file.startsWith(dist + path.sep)) {
    throw new Error('Build asset escaped the dist directory: ' + asset)
  }
  await access(file)
}

process.stdout.write('PASS: Vercel root deployment references ' + assets.length + ' existing root-relative assets.\\n')
