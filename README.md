# Concord Client

Cliente desktop nativo do [Concord](https://github.com/opedrou/concord), em Rust, para Windows e
Linux. Entra nas mesmas salas do site e aponta para qualquer servidor Concord: o endereço é
escolhido na primeira abertura.

**Versão atual: v0.1.21.** Baixe na [última release](https://github.com/opedrou/concord-client/releases/latest).

## O que já faz

- **Voz:** microfone com cancelamento de eco, limitador de voz automático ou manual,
  sensibilidade e ganho de entrada. Volume e botão de silenciar por pessoa, troca de dispositivo no meio da call, e
  o fone que cai volta sozinho quando reconecta. Avisa quem não está te ouvindo, call sendo
  gravada e conexão instável. Redução de ruído em quatro níveis, até o GTCRN. Em Configurações ›
  Voz dá pra testar a saída e ouvir a própria voz sem entrar numa call. Atalhos: Ctrl+Shift+M
  liga e desliga o mic, Ctrl+Shift+D o fone.
- **Modo foco:** Ctrl+Shift+F cala a voz de todo mundo menos de quem você marcar, só pra você.
  Quem fala sabe que você não está ouvindo, como no site.
- **Transmitir a tela:** tela inteira ou janela, com o som do que está tocando, em estéreo. Dá
  pra trocar a tela e ligar ou desligar o áudio sem parar a transmissão, com prévia do que está
  saindo. A última tela fica lembrada e pode ser transmitida de novo sem o seletor.
- **Assistir** a transmissão dos outros, com o som, também de quem transmite pelo site, vendo
  quem mais está assistindo. Duplo clique ou `F` alterna a tela cheia, e `T` abre o modo teatro,
  só com a transmissão na janela. Quando a pessoa para, fica o último quadro com o aviso.
- **Soundboard:** toca os sons do grupo pra todo mundo na call, junto com o site, com volume
  separado por pessoa. Dá pra subir, renomear, cortar e apagar sons pelo aplicativo, e ouvir só
  pra você antes.
- **Câmera:** liga a sua pelo botão ou Ctrl+Shift+V, com fundo desfocado ou imagem, e mostra a
  dos outros no tile de voz, no lugar da foto.
- **Chat da call**, junto com o chat da sala no site.
- **Chat de texto** nos canais de texto, em tempo real, com anexos pelo clipe, arrastando o
  arquivo ou colando imagem com Ctrl+V. Links abrem no navegador. O `@` tem autocompletar
  (setas e Tab) e a menção aparece destacada em roxo. A imagem é encolhida antes de enviar, como
  no site.
- **Lista de membros** à direita, com quem está online e quem está em cada canal de voz.
  Clicar na pessoa chama pra call, menciona no chat ou entra no canal de voz dela. Minimiza no
  botão de duas pessoas.
- **Notificações:** aviso do sistema com som quando alguém te chama pra call (botão "Chamar
  pessoas", no app ou no site) ou te marca com `@`. Clicar no aviso abre a call ou o chat.
- **Fica na bandeja:** o X fecha a janela e o Concord segue recebendo avisos. Ele também pode
  abrir junto com o computador, em segundo plano. As duas opções ficam em Configurações ›
  Notificações. O menu da bandeja liga e desliga o mic, sai da call e silencia os avisos por
  1 h.
- **Sons** de entrar, sair, começar a transmitir e ligar ou desligar o mic e o fone.
- **Conta:** foto e senha em Configurações › Perfil. Administradores criam e removem contas,
  mexem nos canais e no webhook do "Chamar pessoas" em Configurações › Admin.
- **Aparência:** tema claro ou escuro, borda de quem fala contínua ou recortada e fundo dos tiles
  chapado ou em degradê.
- **Atualiza sozinho:** confere versão nova a cada 15 min, e a seta verde reinicia na nova. O
  arquivo baixado é conferido pelo SHA-256 da release, e se a versão nova não abrir o app volta
  pra anterior. Em Configurações › Sobre dá pra procurar atualização na hora.

Ainda só no site: assistir junto (YouTube e Jellyfin).

## Instalar

**Windows 11** (o 10 não foi testado): baixe `concord-client-windows-x86_64.exe` e abra. Ele se instala em
`%LOCALAPPDATA%\Programs\Concord`, cria o atalho no Menu Iniciar e na Área de Trabalho e aparece
em "Aplicativos instalados", que é por onde se desinstala; o desinstalar pergunta se apaga também
a config e o login salvo. O arquivo não é assinado: se o SmartScreen bloquear,
clique em "Mais informações" e depois em "Executar assim mesmo".

**Linux (Ubuntu 24.04 ou mais novo, Debian 13 ou mais novo, x86_64):**

```bash
curl -fsSL https://raw.githubusercontent.com/opedrou/concord-client/main/release/install.sh | sh
```

O script baixa a última release, confere o SHA-256 contra o do GitHub, instala em
`~/.local/bin/concord-client` e põe o Concord no menu de aplicativos. Precisa de `curl` e
`sha256sum`.

À mão, se preferir:

```bash
mkdir -p ~/.local/bin
mv ~/Downloads/concord-client-linux-x86_64 ~/.local/bin/concord-client
chmod +x ~/.local/bin/concord-client
~/.local/bin/concord-client
```

Na primeira abertura ele entra no menu de aplicativos. Precisa de PipeWire, e a transmissão usa
o seletor de tela do sistema (xdg-desktop-portal).

**Desinstalar no Linux:** `concord-client --uninstall`. Tira o binário, a entrada do menu e o
ícone, e pergunta se apaga também a config, o log (`~/.config/concord`) e o login salvo.

## Limites conhecidos

- No Linux, o monitor não é mantido aceso enquanto você assiste uma transmissão.
- No Windows, o vídeo da transmissão é codificado na CPU (VP8).
- No chat, selecionar e copiar funciona dentro de uma mensagem, não pegando várias de uma vez.
- O aviso só chega com o Concord aberto, mesmo que só na bandeja. Quem estava offline perde o
  chamado.
- No Linux, a bandeja precisa da extensão AppIndicator, que já vem no Ubuntu. Sem ela, o X
  fecha o app.
- No Linux com Wayland, arrastar arquivo pra janela não anexa. O clipe funciona.
- Cada som da soundboard toca por até 2 min.
- O GTCRN corta o som acima de 8 kHz e soma uns 30 ms de atraso.
- A câmera própria ainda não foi testada com uma webcam de verdade.

## Novidades da v0.1.21

### Novo
- **Câmera própria:** botão na barra da call e Ctrl+Shift+V. Em Configurações › Câmera se escolhe
  a câmera e o fundo: nenhum, desfocado, mesa ou natureza. Sai em 720p com camadas menores, como
  no site.
- **Modo foco:** Ctrl+Shift+F cala a voz de todo mundo menos de quem você marcar no painel de
  volume da pessoa (botão direito no tile). Soundboard e som da transmissão seguem tocando. Uma
  faixa vermelha mostra que está ligado, e quem fala vê que você não está ouvindo.
- **Modo teatro:** `T` ou o botão no tile da transmissão deixa só ela na janela. `F` liga a tela
  cheia e Esc sai.
- **Fim de transmissão:** quando quem você assiste para, fica o último quadro com o aviso. Se a
  pessoa voltar, a transmissão reabre sozinha.
- **Chat da call:** botão na barra. Conversa com o chat da sala no site e some quando a call
  acaba.
- **Soundboard:** em Configurações › Soundboard dá pra ouvir um som só pra você, renomear e cortar
  o começo e o fim, vendo a forma de onda. Em Configurações › Voz, volume geral da soundboard e
  "Minha soundboard", o volume dos sons que você toca.
- **Redução de ruído GTCRN:** quarto nível em Configurações › Voz. Medido com ruído de sala,
  deixa uns 10 dB a menos de ruído que o RNNoise, com a fala no mesmo volume.
- **Perfil:** trocar a foto e a senha em Configurações › Perfil.
- **Admin:** para administradores, Configurações › Admin cria e remove contas, define senha,
  dá ou tira admin, cria, renomeia, ordena e apaga canais e configura o webhook do "Chamar
  pessoas".
- **Aparência:** tema claro ou escuro, borda de quem fala contínua ou recortada e fundo dos tiles
  chapado ou em degradê, em Configurações › Aparência.
- **Imagens no chat** são encolhidas pra 1600 px em JPEG antes de enviar, como no site.

### Interno
- Dependências novas: `tract-onnx`, que roda os modelos do fundo da câmera e do GTCRN em Rust,
  sem DLL; `nokhwa`, que captura a câmera; e `realfft`. Com os modelos embutidos, o binário
  ficou uns 34 MB maior no Linux e 26 MB no Windows.
- Modelos embutidos com as licenças: MediaPipe Selfie (Apache-2.0) e GTCRN (MIT). As imagens de
  fundo são do Unsplash, as mesmas do site.

### Limites conhecidos
- A câmera própria ainda não foi testada com uma webcam de verdade, nem no Windows.
- O GTCRN corta o som acima de 8 kHz e soma uns 30 ms de atraso.
- A borda recortada é uma aproximação da do site.
- O ícone da bandeja e as notificações não mudam com o tema claro.

## Compilar

Precisa de Rust (a versão fica fixa em `rust-toolchain.toml`) e clang 21 ou mais novo no Linux.

```bash
cargo run --release
```

Os binários de Windows e Linux iguais aos da release saem de um container Docker:

```bash
release/release.sh --build    # vão pra target/docker/dist/
```

## Testes

```bash
cargo test

# Contra um servidor de verdade
CONCORD_URL=... CONCORD_USER=... CONCORD_PASS=... cargo test -- --ignored servidor

# Cofre do sistema
cargo test -- --ignored cofre

# Gera snapshots/*.png das telas, sem abrir janela
ICED_TEST_BACKEND=tiny-skia cargo test -- --ignored prints
```

## Licença

MIT. As fontes em `assets/fonts` são instâncias estáticas de Bricolage Grotesque e Hanken Grotesk,
sob a SIL Open Font License.
