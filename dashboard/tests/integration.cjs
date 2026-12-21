// Started by crates/server/src/browser_test.rs with an isolated working directory.
const assert = require('node:assert/strict')
const fs = require('node:fs')
const path = require('node:path')
const { chromium } = require('playwright-core')

async function test() {
  const [origin, pin] = process.argv.slice(2)
  const code = fs.readFileSync(0, 'utf8')
  const executablePath = process.env.MURMURIO_BROWSER
  const browser = await chromium.launch({
    ...(executablePath ? { executablePath } : { channel: 'chrome' }),
    args: ['--ignore-certificate-errors-spki-list=' + pin],
  })
  try {
    const page = await browser.newPage({ viewport: { width: 1280, height: 720 }, reducedMotion: 'reduce' })
    page.setDefaultTimeout(8000)
    const click = selector => page.locator(selector).click()
    const wait = selector => page.locator(selector).waitFor()
    const shot = async name => {
      if (process.env.DASHBOARD_SHOTS) await page.screenshot({ path: path.join(process.env.DASHBOARD_SHOTS, name + '.png') })
    }
    let errors = 0
    page.on('pageerror', () => errors++)
    await page.addInitScript(() => {
      navigator.clipboard.writeText = async text => { window.copied = text }
    })

    const response = await page.goto(origin)
    assert.equal(response.status(), 200)
    assert.equal((await response.serverAddr()).ipAddress, '127.0.0.1')
    assert.equal((await response.securityDetails()).protocol, 'TLS 1.3')
    assert.equal(response.headers()['cache-control'], 'no-store')
    assert.equal(await page.locator('#root > *').count(), 0)
    await page.locator('#code').focus()
    await page.keyboard.insertText(code)
    await page.keyboard.press('Enter')
    await wait('#status:has-text("Paused")')
    await click('#control')
    await wait('#confirm[open]')
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel')
    await click('#approve')
    await wait('#lines .preview')
    assert.equal(await page.locator('#lines input').count(), 0)
    assert.ok(await page.locator('#copyNew').isDisabled())
    fs.writeFileSync('final', '')
    await wait('#lines input')
    assert.equal(await page.locator('#lines .preview').count(), 0)
    await shot('live')
    await click('#lines .text')
    await wait('#message:has-text("Copied 1 line")')
    assert.ok(await page.evaluate(() => window.copied.endsWith(' · Microphone · A entrega ficou para sexta.')))
    assert.ok(await page.locator('#copyNew').isEnabled())
    assert.ok(!await page.isVisible('#clipboard'))
    await click('#clearSelected')
    for (const [width, height] of [[1920, 1080], [992, 720], [991, 720], [736, 720], [735, 720], [640, 360]]) {
      await page.setViewportSize({ width, height })
      await page.waitForFunction(() => {
        const button = document.querySelector('#control').getBoundingClientRect()
        return document.body.scrollWidth <= innerWidth && button.top >= 0 && button.bottom <= innerHeight &&
          document.querySelector('#monitor').hasAttribute('popover') === (innerWidth < 992)
      })
    }
    await page.emulateMedia({ forcedColors: 'active' })
    await page.locator('#monitorToggle').press('Enter')
    await wait('#monitor:popover-open')
    await page.keyboard.press('Escape')
    await wait('#monitorToggle:focus')
    await page.emulateMedia({ forcedColors: 'none' })
    await page.setViewportSize({ width: 1280, height: 720 })
    await click('#copyNew')
    await wait('#write:enabled')
    await page.keyboard.press('Enter')
    await wait('#message:has-text("Copied 1 line")')
    await wait('#copyNew:disabled')
    assert.ok(await page.evaluate(() => window.copied.endsWith(' · Microphone · A entrega ficou para sexta.')))

    await click('#control')
    await wait('#status:has-text("Paused")')
    await click('[data-page=metrics]')
    const metric = '#graphs figure:has(h2:text("First text"))'
    await click(metric + ' summary')
    await wait(metric + ' tbody td:text-is("430") >> nth=0')
    await shot('metrics')
    await click('[data-page=history]')
    await page.fill('#query', 'missing')
    await wait('#noResults:has-text("No matching")')
    await page.fill('#query', 'entrega')
    await click('#results button')
    await click('#play')
    await page.waitForFunction(() => document.querySelector('audio')?.currentTime > 0)
    const stopped = page.waitForResponse(r => r.url().includes('/playback/') && r.request().method() === 'DELETE')
    await click('#play')
    assert.ok((await stopped).ok())
    assert.equal(await page.locator('audio[src]').count(), 0)
    await click('#remove')
    await wait('#confirm[open]')
    assert.equal(await page.evaluate(() => document.activeElement.textContent), 'Cancel')
    await page.keyboard.press('Escape')
    assert.equal(await page.evaluate(() => document.activeElement.id), 'remove')
    await click('#remove')
    await click('#approve')
    await wait('#noResults:has-text("No matching")')
    assert.equal(await page.locator('#root').getByText(/entrega/).count(), 0)
    await click('[data-page=live]')
    assert.equal(await page.locator('#lines tr').count(), 0)

    await click('[data-page=metrics]')
    await wait(metric)
    fs.writeFileSync('lock', '')
    await wait('#gate')
    assert.equal(await page.locator('#root > *').count(), 0)
    if (await page.locator('#reconnect').isVisible()) await click('#reconnect')
    await wait('#issue:has-text("Access ended")')
    assert.equal(await page.locator('#root > *').count(), 0)
    assert.equal(errors, 0)
    console.log('Integrated HTTPS dashboard passed in ' + browser.version())
  } finally {
    await browser.close()
  }
}
test().catch(error => { console.error(error); process.exitCode = 1 })
