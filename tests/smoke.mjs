import { chromium } from "playwright-core";
import { pathToFileURL } from "node:url";
import path from "node:path";
import assert from "node:assert/strict";
const browser = await chromium.launch({
  executablePath:
    process.env.CHROME_PATH ||
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
  headless: true,
});
try {
  const p = await browser.newPage({ viewport: { width: 1152, height: 866 } });
  const errors = [];
  p.on("pageerror", (e) => errors.push(e.message));
  p.setDefaultTimeout(4000);
  await p.goto(pathToFileURL(path.resolve("preview/index.html")).href);
  const nav = async (n) => {
    await p.locator("nav button").nth(n).click();
    await p.evaluate(() => document.fonts.ready);
    await p.waitForTimeout(240);
  };
  for (let i of [0, 1, 2]) {
    await nav(i);
    if (i === 2) await p.getByTitle("테마 전환").click();
    await p.waitForTimeout(200);
    assert.equal(await p.locator(".shell.dark").count(), i === 2 ? 1 : 0);
    await p.screenshot({ path: "preview/" + ["A", "B", "C"][i] + ".png" });
    console.log(
      i,
      await p
        .locator("main")
        .evaluate((m) => [
          m.clientHeight,
          m.scrollHeight,
          m.clientWidth,
          m.scrollWidth,
        ]),
    );
  }
  await nav(1);
  assert.equal(await p.locator(".shell.dark").count(), 1);
  await p.screenshot({ path: "preview/B-dark.png" });
  await nav(0);
  await p.screenshot({ path: "preview/A-dark.png" });
  await nav(2);
  await p.getByTitle("일시정지").click();
  await p.getByTitle("재개").click();
  await nav(1);
  await p.getByText("거절", { exact: true }).click();
  await p.getByText("수락하고 저장").click();
  await nav(0);
  const files = p.locator("input[type=file]:not([webkitdirectory])");
  await files.setInputFiles(
    ["보고서.txt", "빈 파일.txt"].map((name, i) => ({
      name,
      mimeType: "text/plain",
      buffer: Buffer.from(i ? "" : "abc"),
    })),
  );
  await p.getByText(/파일 2개 · 폴더 1개/).click();
  assert.match(await p.locator(".contents-list").innerText(), /빈 파일.txt/);
  await p.getByText("승인 요청 보내기").click();
  await p.locator(".contents-list summary").click();
  assert.match(await p.locator(".contents-list").innerText(), /보고서.txt/);
  await p.getByText("거절", { exact: true }).click();
  await nav(0);
  await files.setInputFiles({
    name: "테스트.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("test"),
  });
  await p.getByText("승인 요청 보내기").click();
  assert.match(await p.locator("main").innerText(), /테스트.txt/);
  for (const [width, height] of [
    [800, 600],
    [375, 780],
  ]) {
    await p.setViewportSize({ width, height });
    for (const i of [0, 1, 2, 3]) {
      await nav(i);
      const dx = await p
        .locator("main")
        .evaluate((e) => e.scrollWidth - e.clientWidth);
      assert(dx < 2, "overflow " + width + " " + i + " " + dx);
    }
  }
  await p.setViewportSize({ width: 1152, height: 768 });
  await p.getByTitle("설정").click();
  await p.getByLabel("전체 송신 속도").selectOption("5");
  await p.getByLabel("연결 복구 시 자동 이어받기").check();
  assert.equal(await p.getByLabel("전체 송신 속도").inputValue(), "5");
  assert(await p.getByLabel("연결 복구 시 자동 이어받기").isChecked());
  await p.getByLabel("동시에 보내기").selectOption("3");
  await p.getByLabel("동시에 받기").selectOption("2");
  await p.getByRole("switch").last().check();
  assert.equal(await p.getByLabel("동시에 보내기").inputValue(), "3");
  assert.equal(await p.getByLabel("동시에 받기").inputValue(), "2");
  await p.getByText("전송 대기열", { exact: true }).scrollIntoViewIfNeeded();
  await p.screenshot({ path: "preview/settings.png" });
  assert.deepEqual(errors, []);
  console.log("Preview checks passed");
} finally {
  await browser.close();
}
