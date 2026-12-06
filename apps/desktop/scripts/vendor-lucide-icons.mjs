#!/usr/bin/env node
/**
 * Vendors Lucide iconNode data from apps/app lucide-react into static SVGs
 * under apps/desktop/assets/icons/lucide/. Deterministic output; commit the SVGs.
 */
import { copyFileSync, mkdirSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const desktopRoot = join(dirname(fileURLToPath(import.meta.url)), '..')
const repoRoot = join(desktopRoot, '..', '..')
const lucideEsm = join(repoRoot, 'apps/app/node_modules/lucide-react/dist/esm/icons')
const outDir = join(desktopRoot, 'assets/icons/lucide')
const licenseSrc = join(repoRoot, 'apps/app/node_modules/lucide-react/LICENSE')

const ICONS = [
  'bot',
  'list-checks',
  'hash',
  'brain',
  'calendar-clock',
  'monitor-smartphone',
  'plug',
  'server',
  'settings',
]

function attrsToString(attrs) {
  const keys = Object.keys(attrs).filter((k) => k !== 'key').sort()
  return keys.map((k) => `${k}="${attrs[k]}"`).join(' ')
}

function nodeToElement([tag, attrs]) {
  const a = attrsToString(attrs)
  return a ? `  <${tag} ${a}/>` : `  <${tag}/>`
}

function iconToSvg(iconData) {
  const size = iconData.size ?? 24
  const inner = iconData.node.map(nodeToElement).join('\n')
  return [
    '<svg xmlns="http://www.w3.org/2000/svg"',
    ` width="${size}" height="${size}"`,
    ` viewBox="0 0 ${size} ${size}"`,
    ' fill="none" stroke="currentColor" stroke-width="2"',
    ' stroke-linecap="round" stroke-linejoin="round">',
    inner,
    '</svg>',
    '',
  ].join('\n')
}

mkdirSync(outDir, { recursive: true })
copyFileSync(licenseSrc, join(outDir, 'LICENSE'))

for (const name of ICONS) {
  const mod = await import(join(lucideEsm, `${name}.mjs`))
  const data = mod.__iconData
  if (!data?.node?.length) {
    throw new Error(`missing icon node for ${name}`)
  }
  writeFileSync(join(outDir, `${name}.svg`), iconToSvg(data), 'utf8')
  console.log(`wrote ${name}.svg (${data.node.length} nodes)`)
}

console.log('lucide icons:', outDir)