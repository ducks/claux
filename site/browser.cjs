// Optional proof against a locally served build. Use the Moist Playwright toolchain.
const { chromium } = require("playwright");
const { AxeBuilder } = require("@axe-core/playwright");
const assert = require("node:assert/strict");
const base = "http://127.0.0.1:14126";
const widths = [320, 390, 768, 900, 1024, 1280, 1536, 1920, 2048, 2560];

async function audit(browser, colorScheme) {
  const context = await browser.newContext({ colorScheme, permissions: ["clipboard-read", "clipboard-write"] });
  const p = await context.newPage();
  await p.goto(base);
  const routes = await p.locator("header nav a").evaluateAll(links => links.map(l => l.pathname));
  for (const route of ["/", ...routes]) {
    if (route !== "/") {
      await p.locator(`header a[href="${route}"]`).click();
      await p.waitForURL(base + route);
    }
    await p.evaluate(() => document.fonts.ready);
    for (const width of widths) {
      await p.setViewportSize({ width, height: 900 });
      const ok = await p.evaluate(() => {
        const root = document.documentElement;
        const word = document.querySelector("h1.wordmark") || document.querySelector(".brand");
        const style = getComputedStyle(word);
        const footer = getComputedStyle(document.querySelector("footer"));
        const claw = getComputedStyle(document.querySelector(".repo i"));
        const variant = root.dataset.scheme === "dark" ? "cream" : "ink";
        return footer.backgroundColor === "rgba(0, 0, 0, 0)" &&
          footer.backgroundImage === "none" &&
          claw.backgroundImage.includes(`claux-claw-${variant}.png`) &&
          root.scrollWidth === root.clientWidth &&
          word.getBoundingClientRect().right <= root.clientWidth &&
          style.fontWeight === "400" && style.transform === "none" &&
          style.fontFamily.includes("Flyrail") &&
          [...document.fonts].some(f => f.family.includes("Flyrail") && f.status === "loaded") &&
          [...document.images].every(i => i.naturalWidth > 0);
      });
      assert(ok, route + width);
      if (route === "/" && process.env.PROOFS && [390, 1536, 2560].includes(width)) {
        await p.screenshot({ path: process.env.PROOFS + "/" + colorScheme + width + ".png", fullPage: true });
      }
    }
    const { violations } = await new AxeBuilder({ page: p }).analyze();
    for (const v of violations) console.error(route, v.id, v.nodes.map(n => n.target));
    assert.equal(violations.length, 0);
    const link = p.locator("header nav a").first();
    const accented = a => getComputedStyle(a).color ===
      getComputedStyle(document.querySelector(".tagline, article h1")).color &&
      getComputedStyle(a).textDecorationLine === "none";
    const repo = p.locator("footer .repo");
    await repo.hover();
    assert(await repo.evaluate(accented));
    await link.hover();
    assert(await link.evaluate(accented));
    await p.mouse.down();
    for (const target of [link, ...(route === "/" ? [] : [p.locator("[aria-current]")])]) {
      assert(await target.evaluate(accented));
    }
    await p.mouse.move(0, 0);
    await p.mouse.up();
    for (const button of await p.locator("pre button").all()) {
      await button.click();
      await button.filter({ hasText: "Copied" }).waitFor({timeout:3000});
      assert.equal(await button.innerText(), "Copied");
      assert.equal(await p.evaluate(() => navigator.clipboard.readText()),
        (await button.locator("xpath=../code").textContent()).trimEnd());
    }
  }
  await p.locator(".brand").click();
  await p.goBack();
  assert.equal(p.url(), base + "/colophon/");
  await p.goForward();
  assert.equal(p.url(), base + "/");
  await p.locator("#scheme").focus();
  await p.keyboard.press("Space");
  await p.reload();
  assert.notEqual(await p.locator("html").getAttribute("data-scheme"), colorScheme);
  await p.keyboard.press("Tab");
  assert(await p.locator(":focus-visible").count());
  await p.goto(base + "/docs/");
  await p.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: undefined }));
  await p.locator("pre button").first().click();
  assert.equal(await p.locator("pre button").first().innerText(), "Copy manually");
  assert.equal(await p.evaluate(() => getSelection().toString().trim()), "cargo install claux");
  await context.close();
  console.log(colorScheme, "passed");
}

(async () => {
  const browser = await chromium.launch({ executablePath: process.env.CHROMIUM, chromiumSandbox: true });
  try {
    for (const theme of ["dark", "light"]) await audit(browser, theme);
    const page = await browser.newPage({ javaScriptEnabled: false });
    await page.goto(base);
    await page.locator(".actions a[href='/docs/']").click();
    assert(await page.locator("pre code").first().isVisible());
    assert(await page.locator("#scheme").isHidden());
  } finally {
    await browser.close();
  }
})();
