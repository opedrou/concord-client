// Chrome na sala de teste do site, conversando com o `bancada_foco` pela entrada e pela saída.
// "anel" diz o que o tile de cada pessoa mostra do foco dela (`data-concord-focus`), "faixa"
// diz se a faixa MODO FOCO do site está na tela, e "foco" aperta Ctrl+Shift+F no site. Usa o
// puppeteer da bancada do spike.
import { createRequire } from 'node:module';
import { createInterface } from 'node:readline';
const require = createRequire(process.env.CONCORD_BANCADA + '/');
const puppeteer = require('puppeteer-core');

const { CONCORD_URL: base, CONCORD_ROOM: room, CONCORD_USER: user, CONCORD_PASS: pass, OUT } = process.env;
const ordens = createInterface({ input: process.stdin })[Symbol.asyncIterator]();
const proxima = async () => (await ordens.next()).value;

const browser = await puppeteer.launch({
  executablePath: '/opt/google/chrome/chrome',
  headless: 'new',
  userDataDir: `${OUT}/perfil-foco`,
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
  console.log('WEB NA SALA');

  for (let ordem = await proxima(); ordem && ordem !== 'fim'; ordem = await proxima()) {
    if (ordem === 'anel') {
      // Dá um tempo pro atributo do outro lado chegar.
      await new Promise((r) => setTimeout(r, 1500));
      const aneis = await page.evaluate(() => [...document.querySelectorAll('[data-concord-focus]')].map((e) => e.getAttribute('data-concord-focus')));
      console.log('WEB ANEL', aneis.length ? aneis.join(',') : 'nenhum');
    } else if (ordem === 'faixa') {
      const faixa = await page.evaluate(() => [...document.querySelectorAll('[role=status]')].map((e) => e.textContent).find((t) => t.includes('MODO FOCO')) ?? '');
      console.log('WEB FAIXA', faixa || 'sem');
    } else if (ordem === 'foco') {
      await page.keyboard.down('Control');
      await page.keyboard.down('Shift');
      await page.keyboard.press('KeyF');
      await page.keyboard.up('Shift');
      await page.keyboard.up('Control');
      await new Promise((r) => setTimeout(r, 800));
      console.log('WEB FOCO apertou');
    } else if (ordem === 'print') {
      await page.screenshot({ path: `${OUT}/foco-web.png` });
      console.log('WEB PRINT', `${OUT}/foco-web.png`);
    }
  }
  console.log('WEB OK');
} finally {
  await browser.close();
}
