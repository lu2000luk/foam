#!/usr/bin/env node
// Starts the foam program for this computer. The release workflow puts one per platform next to this file.
// shortcut: every install downloads the programs of all platforms, split them into packages when that gets too slow
const { spawn } = require('node:child_process')
const { join } = require('node:path')

const platform = `${process.platform}-${process.arch}`
const foam = spawn(join(__dirname, platform, 'foam'), process.argv.slice(2), { stdio: 'inherit' })

// foam cleans up before it stops, so pass the signal on and wait. On Windows Ctrl+C reaches foam by itself, and kill() would cut it off.
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => process.platform === 'win32' || foam.kill(signal))
foam.on('error', (error) => {
  console.error(error.code === 'ENOENT' ? `foam does not support ${platform} yet` : `foam could not start: ${error.message}`)
  process.exitCode = 1
})
foam.on('exit', (code) => {
  process.exitCode = code ?? 1
})
