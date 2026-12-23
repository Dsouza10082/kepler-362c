# Xtended • Mascote para Rust e Tauri 2

O PNG tem fundo transparente, 4096 × 1792 px e 112 quadros. Cada linha contém 16 quadros de 256 × 256 px, da esquerda para a direita. A origem fica no canto superior esquerdo. Para desenhar o quadro de índice i da linha r, recorte o retângulo (i × 256, r × 256, 256, 256). Exiba em 64 × 64 px lógicos no canto da tela. Os sete estados são sinais visuais e sonoros. A aplicação que hospeda o agente decide quando ativá-los.

## Teste rápido

Extraia o ZIP. Abra `ui/index.html` em um navegador moderno. A prévia funciona sem rede e sem instalação. Selecione um estado, teste o botão Repetir ou ative Reduzir movimento. O ícone recolhe e abre o painel. A janela nativa inicia recolhida, no canto inferior direito do monitor principal. A prévia no navegador inicia expandida.

## Áudio local

O início é silencioso. Clique em Repouso para ouvir o primeiro efeito. A mudança de estado toca um WAV uma vez, interrompendo o anterior. Repetir ou clicar no estado selecionado reinicia o efeito. Eventos duplicados do backend não o repetem. Os loops dos sprites e o controle de movimento reduzido são independentes do som.

O volume inicial é de 65%. O seletor Som silencia todos os efeitos. Quando disponível, o armazenamento local do navegador guarda as preferências. Se o navegador bloquear a reprodução automática, clique em Repetir. Os sete efeitos originais foram gerados com Sound. Cada arquivo foi editado para ajustar volume, entrada e decaimento e exportado como WAV PCM de 16 bits, estéreo, a 48 kHz. A pasta mp3 contém versões compactas opcionais.

## Mapeamento de eventos

| Linha | Valor emitido | Duração por quadro | Comportamento |
| --- | --- | --- | --- |
| 0 | `repouso` | 200 ms | Respiração e piscar, ciclo de 3,2 s |
| 1 | `analise` | 100 ms | Varredura ciano, ciclo de 1,6 s |
| 2 | `execucao` | 50 ms | Setas laranja, ciclo de 0,8 s |
| 3 | `vulnerabilidade_encontrada` | 100 ms | Inseto magenta, ciclo de 1,6 s |
| 4 | `alerta` | 100 ms | Triângulo amarelo, ciclo de 1,6 s |
| 5 | `tentativa_invasao` | 100 ms | Escudo vermelho, ciclo de 1,6 s |
| 6 | `conclusao` | 100 ms | Salto e confirmação verde, uma vez, mantém o quadro 15 |

Os estados com repetição continuam até outro evento. Para voltar ao repouso, emita `repouso`. No modo de movimento reduzido, o campo `poster` define o quadro estático. Para um alerta efetivo, indique também a mensagem e a ação recomendada no painel do seu agente.

## Executar a demonstração nativa

Com Rust estável, Cargo, os pré-requisitos de desktop do Tauri 2 e o CLI v2 instalados, abra o terminal na pasta que contém `src-tauri` e execute `cargo tauri dev`. Para instalar o CLI, use `cargo install tauri-cli --version "^2" --locked`. A primeira compilação precisa das dependências Rust. Não há servidor de desenvolvimento nem dependências JavaScript no aplicativo. O projeto usa Tauri a partir da versão 2.12.1. O posicionamento exato depende do gerenciador de janelas, especialmente no Wayland.

O botão × encerra a janela nativa. O botão − ou a tecla Esc recolhe o painel. Esses controles demonstram o comportamento do ícone. A conversa, o microfone e as outras funções do Xtended ficam no aplicativo principal.

## Integrar em um projeto existente

Copie `ui/xtended-agent.png`, `ui/atlas.js` e `ui/sprite.js`, além de `ui/sound.js` e da pasta `ui/audio` para a pasta pública do seu frontend e carregue os scripts nessa ordem. O JSON equivalente fica em `ui/xtended-agent.json`. Use o manifesto JSON diretamente se o seu projeto tiver um bundler. Mantenha o campo image relativo à página ou ajuste-o para a URL local correta. O arquivo atlas.js permite abrir a demonstração via file sem fetch.

Exemplo mínimo para o frontend com o recurso withGlobalTauri habilitado e permissão para ouvir eventos.

```html
<canvas id="mascote" width="256" height="256" style="width:64px;height:64px"></canvas>
<script src="atlas.js"></script>
<script src="sprite.js"></script>
<script src="sound.js"></script>
<script src="integracao.js"></script>
```

Em `integracao.js`, após o carregamento do canvas, use o código abaixo.

```js
const sprite = new window.XtendedSprite(window.XTENDED_ATLAS, [
  document.querySelector('#mascote')
]);
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const sound = new window.XtendedSound(window.XTENDED_ATLAS);
sound.configure(true, 0.65);
let current = 'repouso';
const off = window.__TAURI__.event.listen('xtended:estado', ({ payload }) => {
  if (payload === current || !sprite.play(payload, reduced.matches)) return;
  current = payload;
  sound.play(payload);
});
window.addEventListener('pagehide', async () => {
  sprite.stop();
  sound.stop();
  (await off)();
}, { once: true });
```

Se o projeto já usa módulos, utilize listen de @tauri-apps/api/event. No Rust, envie o identificador como uma string após o registro do listener.

```rust
use tauri::{AppHandle, Emitter};

fn mostrar_analise(app: &AppHandle) -> tauri::Result<()> {
    app.emit("xtended:estado", "analise")
}
```

O exemplo no ZIP usa o comando simular para testar o caminho de ida e volta entre os botões e Rust. Em produção, mantenha o estado real no backend e sincronize a interface ao abrir ou recarregar a janela. A animação de tentativa de invasão indica uma tentativa detectada e não confirma o bloqueio.

## Editar a arte

Apenas para gerar outra versão do PNG, use Node.js 24 na pasta `arte`. Execute `npm install` e depois `node gerar.cjs`. Os desenhos e movimentos estão em `desenho.cjs`. O gerador grava `xtended-novo.png` no diretório de execução, preservando o PNG original.

## Validação

Foram verificados os arquivos WAV e MP3, os controles de áudio com reprodução simulada, o canal alfa, os 112 recortes, as margens e a lógica do player com eventos simulados em Node. A compilação nativa e a aparência da janela no sistema de destino precisam de validação local.

## Referências do Tauri

- [Pré-requisitos](https://v2.tauri.app/start/prerequisites/)
- [Eventos do Rust para a interface](https://v2.tauri.app/develop/calling-frontend/)
- [Configuração](https://v2.tauri.app/reference/config/)
- [Área útil do monitor](https://docs.rs/tauri/latest/tauri/window/struct.Monitor.html#method.work_area)
