# Optimizer — custo fixo do schema de `lookup`

## Perfil e seleção

- `crates/tupi-app/src/app.rs:1330` calcula o custo das ferramentas expostas a cada passo; `:1366` exclui esse custo no passo final, que não envia ferramentas. `:1409` soma o custo ao estimar o prompt.
- `crates/tupi-tools/src/tools/lookup/params.rs:414` repete na descrição raiz o formato já descrito em `ops` (`:419`). Também menciona `mode`, atalho que o parser aceita, mas que o schema não publica.
- Candidato único: remover a descrição redundante, sem alterar o parser, tipos, campos obrigatórios, opções ou respostas. O processamento continua linear no tamanho do schema; a economia é um termo fixo por chamada com `lookup` exposta.

## Estado e verificação pendente

Nenhum código de produção foi alterado. `edit` recusou a rota literal porque a chamada incluiu `symbol` vazio. Antes de aplicar a alteração, medir o payload serializado de `lookup` com `tupi_kernel::tools_payload` e o estimador do projeto. Depois, repetir a medição e rodar os testes do parser, a suíte, a formatação e o Clippy. O estimador não mede cobrança real; validar essa diferença na telemetria do provedor. Nenhum PR foi aberto.
