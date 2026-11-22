# Tupi

Cliente de terminal para o [Agent Client Protocol](https://agentclientprotocol.com).
O Tupi conversa por stdio com um agente por sessão. O agente controla o
contexto, o modelo, a autenticação e as próprias ferramentas. Não há chamadas
diretas a providers nem fallback.

## Começar

Abra `tupi` no diretório do projeto. Se não houver preferência salva, a TUI
lista os executáveis detectados no `PATH`. Digite `/acp ` e use **Tab** para
completar `codex` ou `opencode`. A escolha fica salva localmente por projeto
quando a sessão abrir. `tupi --agent codex` e `tupi --agent opencode` valem só
para a execução atual. Reabrir o Tupi ou trocar de agente inicia uma sessão
nova, sem reenviar o histórico da anterior.

| Agente | Executável no `PATH` | Instalação e autenticação |
|---|---|---|
| Codex | `codex-acp` | Instale o [adaptador ACP](https://github.com/agentclientprotocol/codex-acp), por exemplo com `npm install -g @agentclientprotocol/codex-acp`. Faça login no Codex fora do Tupi. |
| OpenCode | `opencode` | [Instale o OpenCode](https://opencode.ai/download) e faça login com `opencode auth login`. O Tupi executa `opencode acp`. |

A detecção não lança os executáveis, não instala nada e não verifica login.

## Documentação do projeto

O Tupi oferece automaticamente o MCP `tupi-docs` com `docs map`, `docs query`
e `docs read`. Declare as pastas em `ai.project.json`, por exemplo:

```json
{
  "name": "meu-projeto",
  "docs_folders": ["docs"]
}
```

Sem `docs_folders`, o MCP informa que não há acervo; não lê o repositório
inteiro. A busca lexical roda localmente, sem embeddings ou escrita no
projeto. O agente decide quando consultar. O Tupi não altera seu prompt ou
configuração global.

Pedidos de permissão que chegam pelo ACP exigem decisão na TUI. Use
**Page Up / Page Down** para revisar a operação antes de escolher; o Tupi
oferece somente decisões pontuais, não permissões permanentes. O sandbox e
as ferramentas nativas continuam sob a política do agente. O dashboard, o SDD
e os subagentes do antigo runtime do Tupi não fazem parte do fluxo ACP.

## Requisitos

- Toolchain Rust com suporte a `edition = "2024"`.
- Codex ACP ou OpenCode, instalado e autenticado separadamente para conversar.

## Instalação

`tupi install` declara o diretório do executável em execução no `PATH` do
usuário, gravando um bloco marcado no arquivo de inicialização do shell. Não
copia o binário e nunca exige root/administrador.

```bash
# na raiz do workspace, sobre o binário recém-compilado
cargo build --release
./target/release/tupi install

# dry run: mostra o arquivo e o bloco sem escrever nada
./target/release/tupi install --print

# força um shell quando a detecção não for confiável
./target/release/tupi install --shell fish
```

Depois que o diretório estiver no `PATH` de um shell novo, a forma curta
`tupi install` funciona.

`--shell` aceita `auto` (padrão), `bash`, `zsh`, `fish`, `posix` e
`powershell`. No modo `auto`, o shell vem de `$SHELL`, com fallback para os
arquivos de inicialização que já existem:

| Shell | Arquivo | Linha gravada |
|---|---|---|
| `zsh` | `~/.zshrc` | `export PATH="<dir>:$PATH"` |
| `bash` | `~/.bashrc` | `export PATH="<dir>:$PATH"` |
| `fish` | `~/.config/fish/config.fish` | `set -gx PATH "<dir>" $PATH` |
| `posix` | `~/.profile` | `export PATH="<dir>:$PATH"` |
| `powershell` | `$PROFILE` (`Documents/PowerShell/...`) | `$env:Path = "<dir>;$env:Path"` |

O bloco é delimitado por dois marcadores fixos:

```text
# >>> tupi install >>>
export PATH="/home/ana/.cargo/bin:$PATH"
# <<< tupi install <<<
```

Rodar o comando de novo substitui o bloco no lugar, então ele nunca é
duplicado e tudo fora dos marcadores fica byte a byte igual. Uma segunda
execução com o mesmo diretório reporta `já-presente` e não escreve nada; só o
diretório muda quando o binário se move. O relatório lista o diretório
declarado, o arquivo tocado (`criado`, `atualizado` ou `já-presente`) e o
comando para reabrir o shell.

O `PATH` novo só vale em shells novos: reabra o terminal (ou dê `source` no
arquivo) antes de chamar `tupi` pelo nome. `tupi install` nunca pede a chave de
API, nunca abre o store de sessão e nunca sobe a TUI.

## Preferência local

O Tupi guarda apenas a escolha de agente em `$XDG_STATE_HOME/tupi/acp/` (ou
`~/.local/state/tupi/acp/`). A TUI não lê `.env` para configurar providers.

## Controles

- **Enter** envia a mensagem; **Shift+Enter** insere uma quebra de linha.
- **Tab** completa `/acp`; **↑ / ↓** percorrem as sugestões.
- **Page Up / Page Down** ou a roda do mouse rolam o histórico.
- **Esc** cancela o turno; no modal de permissão, recusa.
- **Ctrl+C** sai.

## Arquitetura

A TUI usa o contrato de sessão em `tupi-kernel`. `tupi-acp` implementa ACP
v1; o binário `tupi` liga seleção, sessão e MCP de documentação.
Veja [`docs/architecture.md`](docs/architecture.md).

## Testes

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

Os testes ACP e MCP usam subprocessos locais, sem autenticação ou rede.
Os testes de transporte e de terminal usam `python3`.
`tupi telemetry` continua lendo relatórios locais existentes.
