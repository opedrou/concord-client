// Chrome na sala de teste do site, conversando com o `bancada_chat_call`: espera ver no chat da
// sala a mensagem que o cliente manda, depois escreve a dele pra o cliente receber. Usa o
// puppeteer da bancada.
import { createRequire } from 'node:module';
import { createInterface } from 'node:readline';
const require = createRequire(process.env.CONCORD_BANCADA + '/');
const puppeteer = require('puppeteer-core');

const { CONCORD_URL: base, CONCORD_ROOM: room, CONCORD_USER: user, CONCORD_PASS: pass, OUT, RUN: run } = process.env;
const ordens = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const ordem = async (esperada) => {
  const { value } = await ordens.next();
  if (value !== esperada) throw new Error(`esperava "${esperada}", veio "${value}"`);
};

const browser = await puppeteer.launch({
  executablePath: '/opt/google/chrome/chrome',
  headless: 'new',
  userDataDir: `${OUT}/perfil-chat-call`,
  args: ['--use-fake-ui-for-media-stream', '--use-fake-device-for-media-stream', '--autoplay-policy=no-user-gesture-required', '--no-first-run', '--mute-audio'],
});
try {
  const page = await browser.newPage();
  await page.setViewport({ width: 1280, height: 800 });
  await page.goto(`${base}/login`, { waitUntil: 'domcontentloaded' });
  await page.evaluate(async (u, p) => {
    await fetch('/api/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ username: u, password: p }) });
  }, user, pass);
  await page.goto(`${base}/rooms/${room}`, { waitUntil: 'domcontentloaded' });
  await page.waitForSelector('button[title="Soundboard"]', { timeout: 60000 });
  // O botão do chat fica no cabeçalho do palco, o único com aria-pressed.
  await page.click('header button[aria-pressed]');
  await page.waitForSelector('.lk-chat-form-input', { visible: true, timeout: 10000 });
  console.log('WEB NA SALA');

  // App -> site: a mensagem do cliente aparece no chat, com o nome de quem mandou.
  await ordem('ouvir');
  const doApp = `app-1 ${run}`;
  await page.waitForFunction((t) => [...document.querySelectorAll('.lk-chat-entry')].some((e) => e.innerText.includes(t)), { timeout: 20000 }, doApp);
  const entrada = await page.evaluate((t) => {
    const e = [...document.querySelectorAll('.lk-chat-entry')].find((x) => x.innerText.includes(t));
    return { nome: e.querySelector('.lk-participant-name')?.innerText ?? '', hora: e.querySelector('.lk-timestamp')?.innerText ?? '' };
  }, doApp);
  console.log('WEB VIU', JSON.stringify(entrada));
  await page.screenshot({ path: `${OUT}/chat-call-web.png` });

  // Site -> app.
  await ordem('falar');
  await page.type('.lk-chat-form-input', `web-1 ${run}`);
  await page.click('.lk-chat-form-button');
  await page.waitForFunction((t) => [...document.querySelectorAll('.lk-chat-entry')].some((e) => e.innerText.includes(t)), { timeout: 10000 }, `web-1 ${run}`);
  console.log('WEB ENVIOU');
  await ordem('fim');
  console.log('WEB OK');
} finally {
  await browser.close();
}
