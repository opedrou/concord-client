// Chrome na sala só olhando: uma linha por segundo com o que chega de vídeo, pro
// `bancada_camera_propria` conferir o tamanho da faixa de câmera e que ela some ao desligar.
// Não publica nada. Usa o puppeteer da bancada do spike.
import { createRequire } from 'node:module';
const require = createRequire(process.env.CONCORD_BANCADA + '/');
const puppeteer = require('puppeteer-core');

const { CONCORD_URL: base, CONCORD_ROOM: room, CONCORD_USER: user, CONCORD_PASS: pass, OUT } = process.env;
const duracao = Number(process.env.DURACAO_MS ?? 40000);
const espera = (ms) => new Promise((r) => setTimeout(r, ms));
const browser = await puppeteer.launch({
  executablePath: '/opt/google/chrome/chrome',
  headless: 'new',
  userDataDir: `${OUT}/perfil-ve`,
  args: ['--autoplay-policy=no-user-gesture-required', '--no-first-run', '--mute-audio'],
});
const page = await browser.newPage();
await page.setViewport({ width: 1280, height: 760 });
await page.evaluateOnNewDocument(() => {
  window.conexoes = [];
  const Original = window.RTCPeerConnection;
  window.RTCPeerConnection = class extends Original {
    constructor(...args) {
      super(...args);
      window.conexoes.push(this);
    }
  };
});
await page.goto(`${base}/login`, { waitUntil: 'domcontentloaded' });
await page.evaluate(async (u, p) => { await fetch('/api/auth/login', { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ u, username: u, password: p }) }); }, user, pass);
await page.goto(`${base}/rooms/${room}`, { waitUntil: 'domcontentloaded' });
await espera(7000);
console.log('NA SALA');

const ler = () => page.evaluate(async () => {
  const videos = [...document.querySelectorAll('video')].filter((v) => v.videoWidth > 0).map((v) => `${v.videoWidth}x${v.videoHeight}`);
  const recebe = [];
  for (const pc of window.conexoes) {
    const stats = await pc.getStats();
    stats.forEach((r) => {
      if (r.type === 'inbound-rtp' && r.kind === 'video') {
        const c = stats.get(r.codecId);
        recebe.push(`${r.frameWidth ?? 0}x${r.frameHeight ?? 0}/${r.framesPerSecond ?? 0}fps/${(c?.mimeType ?? '').replace('video/', '')}`);
      }
    });
  }
  return { videos, recebe };
});

const inicio = Date.now();
let tirou = 0;
while (Date.now() - inicio < duracao) {
  const { videos, recebe } = await ler();
  console.log(`AMOSTRA t=${Date.now()} videos=${videos.length} ${videos.join(',')} recebe=${recebe.join(',') || '-'}`);
  // Uma imagem com a faixa ligada e outra uns segundos depois (já com o fundo mexido).
  if (videos.length > 0 && tirou < 2 && Date.now() - inicio > 2000 + tirou * 12000) {
    await page.screenshot({ path: `${OUT}/camera-propria-${tirou}.png` });
    tirou += 1;
  }
  await espera(1000);
}
await page.goto('about:blank');
await espera(1500);
await browser.close();
