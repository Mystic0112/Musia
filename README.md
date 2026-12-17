# Musia

Estúdio de produção musical para Windows 11. Importe áudio, monte arranjos, ajuste a mixagem e exporte. No chat você pede mudanças e anexa imagem, vídeo ou áudio. Em Configurações você escolhe, para Claude, Codex e Antigravity, entre o limite da assinatura (pela CLI) e uma chave de API.

## Como rodar

Com Rust 1.95 ou superior e o toolchain MSVC, rode `cargo run --offline -j 4` após baixar as dependências. Para usar o chat pela assinatura, instale a CLI do provedor e entre na sua conta; o Codex também precisa do Node.js. Com chave de API não é preciso instalar nada: a chave fica no Gerenciador de Credenciais do Windows. Anexar vídeo e alguns formatos de áudio exige o ffmpeg no PATH. Em desenvolvimento, `./dev.ps1` ativa a recarga dos arquivos Slint.

Os agentes trabalham em `%LOCALAPPDATA%/Musia`. Os diálogos começam em `Música/Musia`. Ao trocar de música ou fechar, o Musia pergunta se você quer salvar. O que você decidir não salvar ainda fica, por segurança, em `Música/Musia/Backups` (as 20 cópias mais recentes).

## Arquitetura

- Slint exibe a música e o chat. O Rust liga os callbacks da interface ao estúdio.
- SoundCraft edita e renderiza a música em uma thread própria.
- O agente só cria arquivos de música na pasta das músicas: não troca arquivos que já existem nem carrega plugins nativos (`src/studio/agent_rules.rs`).
- No modo API, o Musia fala direto com o provedor (`src/api`) e usa as mesmas ferramentas.
- As CLIs conversam por stdio e chamam `musia mcp`, que acessa o estúdio por uma conexão loopback autenticada.

O Musia ainda não grava voz, gera música com IA nem separa vocais de uma faixa pronta.
