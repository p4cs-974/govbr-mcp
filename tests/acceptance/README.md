# Aceite automatizado de onboarding do govbr-mcp

`run.sh` executa, sem supervisão, o aceite de onboarding de um release
`govbr-mcp-<versão>-x86_64-unknown-linux-gnu.tar.gz` no Linux x86-64. Ele substitui o teste manual: instala o pacote,
roda o `doctor`, registra o servidor nos clientes, faz o fluxo guiado do CNIS, testa seleção de PDF, rollback,
desinstalação e vazamentos, tudo dentro de um sandbox bwrap sem rede e sem privilégios.

O resultado é um `report.json` (máquina) e um `report.md` (humano, em português), além do código de saída.

## Requisitos

- Linux x86-64 com `bwrap` (bubblewrap, testado com 0.12.0) e user namespaces liberados.
- Obrigatórios (sem eles, o código de saída é 4): `bwrap`, `/usr/bin/python3` (3.13), `tar`, `gzip`, `sha256sum`,
  `timeout`, `bash`, `cmp`, `find`, `grep`, `sed`, `realpath`, `readlink`, `mktemp`, `od`.
- Utilitários básicos do coreutils (`cut`, `wc`, `tr`, `date`, `uname`, `ln`, `cp`, `chmod`, `sort`, `ls`, `head`,
  `dirname`, `basename`, `rm`, `mkdir`, `cat`, `sleep`, `env`) são assumidos e não são checados.
- Opcionais (reportados em `host`, não obrigatórios): `claude`, `codex`, `gtk4-broadwayd` (ou `broadwayd`), `zenity`,
  `pdftotext`, `dbus-daemon`. Sem um cliente, os checks dele ficam `ignorado`, nunca `falhou`. Sem `pdftotext`, o
  F1 é `ignorado`. Sem Broadway, o diálogo cai para o zenity simulado.

## Uso

A partir da raiz do repositório:

```bash
./tests/acceptance/run.sh \
  <caminho/para/govbr-mcp-<versão>-x86_64-unknown-linux-gnu.tar.gz>
```

Com teste de rollback para uma versão anterior:

```bash
./tests/acceptance/run.sh \
  <caminho/para/govbr-mcp-<versão>-x86_64-unknown-linux-gnu.tar.gz> \
  --previous <caminho/para/versão-anterior.tar.gz>
```

O `.sha256` deve estar ao lado de cada `.tar.gz`, com o mesmo nome de arquivo (ou informado via `--sha256` /
`--previous-sha256`). Nada no `run.sh` precisa ser editado entre releases:

```bash
./tests/acceptance/run.sh <caminho/para/govbr-mcp-<versão>-x86_64-unknown-linux-gnu.tar.gz> [--previous ...]
```

## Opções

| Opção | Efeito |
| --- | --- |
| `--sha256 <arq>` | `.sha256` do pacote (padrão: `<archive>.sha256`) |
| `--previous <arq.tar.gz>` | release anterior, usado pelo check `H1.rollback` |
| `--previous-sha256 <arq>` | `.sha256` do anterior (padrão: `<previous>.sha256`) |
| `--out <dir>` | saída (padrão: `./govbr-accept-<UTC>/`). Precisa não existir ou estar vazio |
| `--clients auto\|none\|claude,codex` | clientes reais a montar no sandbox (padrão: `auto`, que tenta os dois) |
| `--display auto\|broadway\|simulated` | modo do diálogo de seleção de PDF (padrão: `auto`) |
| `--timeout <s>` | limite global do sandbox em segundos (padrão: 900; precisa de orçamento > 37 s para grupos longos, pois o orçamento interno é 80% e exige `MIN_LONG_BUDGET_S = 30 s`) |
| `--keep-work` | não apaga a área de trabalho ao final |
| `-h`, `--help` | ajuda |

## Checksum do pacote

O `.sha256` deve ter exatamente uma linha, no formato `<sha256>  <arquivo>` (dois espaços) ou `<sha256> *<arquivo>`
(marcador binário do `sha256sum -b`). Uma terminação CRLF é aceita. O nome na linha tem de ser igual ao do pacote, e o
nome do pacote tem de seguir o padrão `govbr-mcp-<versão>-x86_64-unknown-linux-gnu.tar.gz`. Qualquer outra forma é
`bloqueado` (código 3), antes de qualquer byte do pacote ser extraído ou executado.

## Códigos de saída

| Código | Significado |
| --- | --- |
| 0 | todos os checks passaram (skips são permitidos) e o `inner.py` concluiu |
| 1 | algum check falhou; ou o `inner.py` não concluiu (`completed` não é `true`); ou falta `plan.json`/`results.jsonl`/`summary.json`; ou um id planejado não tem registro (`não executado`); ou um id aparece duplicado; ou a configuração do usuário mudou |
| 2 | uso incorreto (opção desconhecida, valor inválido, `--out` não vazio) |
| 3 | checksum ou nome do arquivo inválido: nada é extraído nem executado |
| 4 | requisito do host ausente (ferramenta ou arquitetura não x86_64) |
| 5 | infraestrutura: o sandbox não iniciou, estourou `--timeout`, o `inner.py` parou por falta de tempo (orçamento = 80% do `--timeout`; os ids restantes saem como `não executado`), foi interrompido (SIGINT/SIGTERM), ou o gerador do relatório excedeu 60 s |

## Contrato do inner.py

O `inner.py` grava `plan.json` (`{"schema":1,"planned":[ids]}`) antes do primeiro check e `summary.json` com
`"completed": true` só depois do último check. Se ele cair, `summary.json` vem com `"completed": false` e o tipo da
exceção em `"error"`. O veredito `APROVADO` exige: `plan.json` e `summary.json` presentes, `completed` verdadeiro,
exatamente um registro por id planejado, e nenhum registro `falhou`. Id planejado sem registro vira um check
`falhou` com detalhe `não executado`. Id repetido em `results.jsonl` vira `falhou`.

## Saídas

Em `--out` ficam:

- `report.json`: `schema`, `verdict` (`PASS`/`FAIL`), `exit_code`, `outcome` (`pass`, `fail`, `blocked` para os
  códigos 3 e 4, `infra` para o código 5), `archive`, `previous`, `host`, `sandbox`, `inner` (presença de plan,
  summary e results, `completed`, ids não executados e `error`), `checks` (inner e host), `counts`, `duration_s` e
  `simulated`.
- `report.md`: o mesmo resumo em português. Também é impresso no terminal. Se o gerador falhar, o `run.sh` escreve um
  relatório mínimo com o veredito de infraestrutura.
- `results.jsonl`, `summary.json` e `plan.json`, escritos pelo `inner.py`.
- `logs/`: saídas do inner. Em `logs/state/` ficam os logs dos fakes: `fake-browse.jsonl` (cliques e tabs do Browse
  falso, incluindo as respostas do fake com seus marcadores `CANARY_*` sintéticos) e `zenity.jsonl` (chamadas do
  zenity simulado, sem texto de argumentos). Nenhum dado pessoal real passa por eles.
- `host-sandbox.log`: stdout e stderr do bwrap e do `timeout`.

Só arquivos e diretórios regulares que o sandbox criou em `out/` são copiados. Links, FIFOs, sockets e dispositivos são
apagados antes da cópia. Os relatórios são escritos em nome temporário e movidos para o nome final, então um arquivo
do sandbox com o mesmo nome nunca vira o relatório.

Os hashes de configuração do usuário nunca aparecem no relatório: só o resultado do check, sem caminhos nem conteúdo.

## Área de trabalho e arquivos temporários

- `${TMPDIR:-/tmp}/govbr-accept.*` (modo 700): cópias verificadas do pacote, a `home/`, `xdg/`, `tmp/`, `out/` e `bin/`
  do sandbox. Removida ao final, também em erro e em SIGINT/SIGTERM, salvo `--keep-work`.
- `${TMPDIR:-/tmp}/govbr-accept-host.*`: checagens do host, metadados e hashes de configuração do usuário. Removida ao
  final do run, na mesma condição.

## Isolamento

- **bwrap sem privilégios**: rede própria sem interfaces (só `lo`), PID, IPC e UTS separados, hostname `aceite`,
  `--die-with-parent`, `--new-session`.
- **Sistema de arquivos**: o host é visto em leitura (`--ro-bind / /`). Ficam ocultos por tmpfs: `/home`, `/root`,
  `/tmp`, `/var/tmp`, `/run`, `/mnt`, `/media` e o `$HOME` do host, se ele não estiver em `/home`. Por cima entram
  só os caminhos abaixo:
  - `/mnt/w`: área de trabalho, leitura e escrita.
  - `/mnt/acc`: esta pasta, somente leitura.
  - `/mnt/clients/claude`: o arquivo do Claude Code, somente leitura (se encontrado).
  - `/mnt/clients/codex/<binário>` e os irmãos `codex-*` do mesmo diretório, um a um e somente leitura (se encontrado).
    O diretório de binários do usuário não entra inteiro.
  - `/mnt` inteiro fica somente leitura depois dos binds (`--remount-ro`), então `/mnt/clients` e `/mnt` não aceitam
    escrita. `/mnt/w` é um bind próprio e segue gravável.
  - Os demais caminhos do host continuam legíveis, mas somente leitura; o sandbox não grava neles.
- **Argumentos e ambiente**: as opções do bwrap (binds, `--setenv`) vão por arquivo (`--args 4`), então
  `/proc/1/cmdline` dentro do sandbox mostra `bwrap --args 4 -- <comando>`, sem caminhos do host nem o canário. O
  ambiente é `env -i` e `--clearenv`. Sem `DISPLAY`, `WAYLAND_DISPLAY`, `DBUS_SESSION_BUS_ADDRESS`, `SSH_AUTH_SOCK`
  nem tokens. `HOME` e os `XDG_*` ficam dentro de `/mnt/w`. `GOVBR_ACCEPT_CANARY` é um marcador de vazamento.
- **Usuário real intocado**: `~/.claude/settings*.json`, `~/.codex/config.toml` e `~/.local/opt/govbr-mcp` são medidos por
  hash antes e depois. Em `~/.claude.json`, que qualquer sessão aberta do Claude Code reescreve, só as entradas
  `mcpServers` (globais e por projeto) entram no hash. Se o arquivo não for lido como JSON (por exemplo, no meio de uma
  escrita), o hash é tentado de novo até 3 vezes, com pausa de 0,5 s, antes de registrar `unreadable`. Qualquer
  diferença falha o aceite (código 1).
- **Pacote verificado antes de tudo**: nome e `sha256` são checados no host. A cópia de trabalho é verificada de novo.
- **Limpeza garantida**: a área de trabalho é apagada ao final, também em timeout e interrupção, salvo `--keep-work`.
  O sandbox morre junto com o runner (exceto no caso de SIGKILL, ver Limitações).

## Checks

Checks do host (`run.sh`):

- `host.tools`: ferramentas obrigatórias e arquitetura x86_64.
- `host.checksum`: nome do arquivo e `.sha256` conferem, antes de qualquer extração.
- `host.config_invariance`: hashes da configuração do usuário iguais antes e depois.
- `host.cleanup`: área de trabalho removida (ou mantida, com `--keep-work`).

Checks do `inner.py` (ids fixos):

- `A1.checksum_inside`: confere o pacote de novo dentro do sandbox antes de extrair.
- `A2.members`: a listagem do `tar` só tem `govbr-mcp-<v>-.../`, sem caminhos absolutos ou `..`.
- `B0.install_previous`: instala o release anterior com o próprio instalador, ou com o do candidato quando o anterior
  não empacota `scripts/install.sh` (rc.3 e antes); só com `--previous`.
- `B1.install_pty`: instalação sob PTY; mensagens, `current` e o SHA do binário conferem.
- `B2.doctor_pty`: `doctor` sob PTY reporta arquitetura, glibc e `initialize`; `browse` ausente é esperado.
- `B3.repeat_install`: segunda instalação não altera o binário.
- `C1.client_print`: `client print` gera o JSON esperado, com e sem `--automate-cnis --pick-cnis`.
- `C2.claude_register`: registro no Claude Code (`--dry-run` não altera nada).
- `C3.claude_no_accidental_replace`: segundo registro sem `--replace` falha e não altera a entrada.
- `C4.codex_register`: registro no Codex (TOML com `[mcp_servers.govbr]`).
- `C5.codex_no_accidental_replace`: sem `--replace`, o TOML alterado fica byte a byte igual.
- `D1.guided_cnis`: servidor lançado pela configuração gerada; `tools/list`, `search_services`, `guide_cnis` e
  `open_service` respondem como o contrato.
- `D2.codex_config_launch`: o mesmo lançamento usando a configuração do Codex.
- `E1.browse_missing`: sem Browse no PATH, o servidor informa `browser_unavailable` e entrega o link oficial.
- `E2.browse_handoff`: fluxo completo com Browse falso (login, escolha, download, parada).
- `E3.salary_consent_refusal`: remuneração exige confirmação; recusa e aceite no diálogo.
- `E4.salary_consent_unavailable`: sem display, o diálogo não é aberto e nada é clicado.
- `F1.picker_cancel_retry`: seletor cancelado e depois um PDF sintético reconhecido, sem vazar caminho ou texto.
- `F2.picker_no_desktop`: sem desktop, `no_desktop` e nenhum diálogo.
- `G1.no_leaks`: procura os marcadores de canário em frames, stderr, transcrições PTY e configurações.
- `H1.rollback`: `rollback` volta ao anterior e volta ao candidato (sem `--previous`, falha sem mudar nada).
- `H2.uninstall`: `uninstall` e `uninstall --all` removem o diretório e não alteram as configurações dos clientes.
- `H3.client_remove`: remove o registro de `govbr` e `govbr-auto` nos clientes presentes.
- `H4.no_leftovers`: nenhum processo residual (`govbr-mcp`, zenity, Broadway, dbus, browse) no sandbox.

## Simulado ou real

Cada check traz o campo `mode` no relatório, que é a fonte de verdade. O esperado é:

- **Real**: instalação, `doctor`, registro nos clientes (sem chamada de modelo), servidor MCP por stdio, PTY e
  `pdftotext`, quando presentes.
- **F1 usa PDF sintético com o servidor real.** O PDF do CNIS é gerado pelo runner, então o conteúdo é sintético. O
  `mode: real` do F1 refere-se ao diálogo: o zenity real, pelo Broadway, quando ele existe no host. Sem Broadway, o
  diálogo é o zenity simulado e o check fica `simulated`.
- **Simulado**: Browse (`fakes/browse`) e fallback de zenity (`fakes/zenity`). O check `E2` é sempre simulado. `E3`
  é real com Broadway e simulado sem ele. `E4` não abre diálogo.

## Limitações

- Portal sintético: o fluxo do CNIS é validado contra um portal controlado, não contra o gov.br ao vivo.
- Sem conversa com LLM: nenhum modelo é chamado. Claude Code e Codex só executam subcomandos locais de registro e
  `--version`.
- Browse falso e nenhum navegador real ou desktop do usuário.
- O isolamento é de namespaces do Linux, não de máquina virtual. O processo roda com o mesmo UID do usuário, dentro de
  um namespace de usuário. Caminhos do host fora dos tmpfs citados em Isolamento são legíveis.
- **SIGKILL no `run.sh` não passa por trap.** Se o runner receber `kill -9`, o sandbox continua rodando até o
  `--timeout` disparar (o bwrap é filho do `timeout`, e `--die-with-parent` só age quando ele sai), e a área
  `govbr-accept.*` e a `govbr-accept-host.*` ficam em `${TMPDIR:-/tmp}`. Apague-as à mão depois de confirmar que nada
  mais roda. SIGINT e SIGTERM são tratados normalmente.
- Só Linux x86-64 com bwrap. Não há suporte a macOS nem Windows.
- Sem Claude ou Codex instalados, os checks deles ficam `ignorado`. O `inner.py` decide pela presença de
  `/mnt/w/bin/<cliente>`.
- **Orçamento mínimo de `--timeout`**: o `inner.py` recebe 80% do `--timeout` e exige `MIN_LONG_BUDGET_S = 30 s`
  restantes para grupos longos (`B`–`F`, que iniciam processos). Na prática, isso requer `--timeout` > 37 s; valores
  menores param de forma limpa após `A1`/`A2` com saída 5 (`infra`).
