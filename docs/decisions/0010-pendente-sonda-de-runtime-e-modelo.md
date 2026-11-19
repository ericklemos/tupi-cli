# ADR 0010 (pendente): sonda nativa de runtime externo e modelo gerenciado

**Status: pendente — não decidida e não implementada.** Este arquivo registra a
proposta recusada pela subtarefa T4.3 porque ampliaria poder de execução; nada
aqui existe em código.

## Contexto

Relatos de atrito pediram uma operação nativa que responda "o runtime externo
(Colab) está conectado?" e "o modelo gerenciado está acessível?" sem passar pelo
modelo. Hoje as duas perguntas só têm resposta parcial: nenhuma tool executa
`colab`, faz *ping* de provedor ou abre socket por conta própria. O `shell` recusa
`colab` sempre, com a verificação manual reproduzível na própria recusa
(`crates/tupi-tools/src/tools/shell/mod.rs`), e o `exec` declara os alvos que
aceita (build, check, test, clippy, xtask).

## O que exigiria decisão

- Sonda de rede ao provedor do modelo gerenciado (`ping`/`models`): I/O de rede
  novo, que gasta cota sem passo do modelo e precisa de timeout próprio.
- Execução de `colab` (ou de qualquer binário de runtime) pela allowlist, que
  reproduz exatamente o que [ADR 0004](0004-controle-por-tool.md) corta.
- Orçamento, cache e teto de tempo de uma tool de diagnóstico: número novo em
  `configs/`, não adjetivo em prompt.

## Alternativas em uso até a decisão

Descoberta por `map`/`env` (`kind: vars` devolve plataforma e variáveis da
sessão), configuração de provedor lida do projeto e a verificação manual
reproduzível que a recusa ensina, repetida depois de reconectar para comparar.
Nenhuma delas amplia execução nem muda o contrato de recusa.
