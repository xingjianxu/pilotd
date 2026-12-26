const assert = require("node:assert/strict");
const { chromium } = require(process.env.PILOTD_PLAYWRIGHT_CORE);

function matches(request, scope) {
  return request.url().endsWith("/processes") && request.method() === "POST" &&
    request.postDataJSON()?.scope === scope;
}

async function responseFor(page, scope, action, accept = () => true) {
  const [response] = await Promise.all([
    page.waitForResponse((response) => matches(response.request(), scope) && accept(response.request().postDataJSON()) && response.ok()),
    action(),
  ]);
  return response.json();
}

async function runBrowser(url, test) {
  const browser = await chromium.launch({ executablePath: process.env.PILOTD_CHROMIUM });
  try {
    const page = await browser.newPage({
      ignoreHTTPSErrors: true,
      viewport: { width: 1440, height: 960 },
    });
    page.setDefaultTimeout(15000);
    const errors = [];
    const requests = [];
    page.on("pageerror", (error) => errors.push(error.message));
    page.on("request", (request) => {
      if (request.url().endsWith("/processes")) requests.push(request);
    });
    const click = (name) => page.getByRole("button", { name, exact: true }).click();
    await page.goto(url);
    await page.getByPlaceholder("输入访问密码").fill("1");
    await click("登录");
    await click("dev-local");
    assert.equal(requests.length, 0);
    await test(page, { click, requests });
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

module.exports = { matches, responseFor, runBrowser };
