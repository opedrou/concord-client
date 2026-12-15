# Concord Client

Cliente desktop nativo do [Concord](https://github.com/opedrou/concord), em Rust, para Windows e
Linux. Entra nas mesmas salas do site e aponta para qualquer servidor Concord: o endereço é
escolhido na primeira abertura.

**Versão atual: v0.1.22.** Baixe na [última release](https://github.com/opedrou/concord-client/releases/latest).

## O que já faz

- **Voz:** microfone com cancelamento de eco, limitador de voz automático ou manual,
  sensibilidade e ganho de entrada. Volume e botão de silenciar por pessoa, troca de dispositivo no meio da call, e
  o fone que cai volta sozinho quando reconecta. Avisa quem não está te ouvindo, call sendo
  gravada e conexão instável. Redução de ruído em quatro níveis, até o GTCRN. Em Configurações ›
  Voz dá pra testar a saída e ouvir a própria voz, fora ou dentro da call. Atalhos: Ctrl+Shift+M
  liga e desliga o mic, Ctrl+Shift+D o fone.
- **Modificador de voz** (em teste, vem desligado): em Configurações › Experimental, muda o tom
  da voz que os outros ouvem e põe robô, rádio, eco e reverb, com presets.
- **Modo foco:** Ctrl+Shift+F cala a voz de todo mundo menos de quem você marcar, só pra você.
  Quem fala sabe que você não está ouvindo, como no site.
- **Transmitir a tela:** tela inteira ou janela, com o som do que está tocando, em estéreo. Dá
  pra trocar a tela e ligar ou desligar o áudio sem parar a transmissão, com prévia do que está
  saindo.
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
  mexem nos canais em Configurações › Admin.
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
- Mudar o tom no modificador de voz atrasa a voz uns 15 ms.

## Novidades da v0.1.22

### Novo
- **Modificador de voz** (em teste, vem desligado): em Configurações › Experimental, muda o tom
  da voz que os outros ouvem, mais fino ou mais grosso, e põe robô, rádio, eco e reverb. Seis
  presets preenchem os controles: Nenhum, Esquilo, Monstro, Robô, Rádio e Caverna. O "Ouvir
  minha voz" deixa testar sem entrar numa call. Desligado, o microfone fica como antes.
- **Ouvir minha voz na call:** o interruptor da aba Voz e do modificador também funciona dentro
  da call e toca no fone o que vai pra sala, já com o modificador. Desliga sozinho ao fechar as
  configurações ou sair da call.
- **Aba "Em teste"** na janela de novidades, com o que está em Configurações › Experimental.

### Corrigido
- Os botões da grade da soundboard ficam todos com a mesma altura.

### Removido
- **Som de abertura:** não toca mais nada ao abrir o app. Os outros sons ficam.
- **"Transmitir de novo":** a tela ou janela não fica mais lembrada. No Linux o sistema pergunta
  a cada transmissão, e no Windows o seletor abre sempre na primeira tela.
- **Admin:** sai a seção do webhook do "Chamar pessoas", que o servidor não tem mais e abria com
  erro 404.

### Interno
- Cópia local do `iced_wgpu` que lê do ambiente as opções do DX12. Sem a variável, nada muda.

### Limites conhecidos
- Mudar o tom atrasa a voz uns 15 ms.
- O "Ouvir minha voz" na call chegou no fone uns 120 ms depois, medido num áudio de teste
  isolado. Num fone de verdade não foi medido.
- O modificador de voz ainda não foi testado no Windows.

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
