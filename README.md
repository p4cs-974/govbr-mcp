<img src="assets/icon.svg" width="64" height="64" alt="">

# govbr-mcp

Servidor MCP local e não oficial para encontrar serviços do gov.br. O catálogo inclui CPF, certidão de regularidade fiscal, CNIS, Carteira de Trabalho Digital e Meu Imposto de Renda.

> **Aviso.** Este projeto é não oficial e não tem vínculo com gov.br, INSS ou Governo Federal. Esta é a candidata **1.0.0-rc.3**: local e ainda não publicada. Ela está licenciada sob a [licença MIT](LICENSE).

## Início rápido

Este caminho é para colaboradores privados. Na **1.0.0-rc.3**, o mantenedor entrega três arquivos na mesma pasta: o `.tar.gz`, o `.sha256` e o `install.sh`. Pacotes futuros gerados a partir deste ramo também trazem `scripts/install.sh` dentro do `.tar.gz`, com permissão 0644, executado com `bash scripts/install.sh`.

Na pasta desses arquivos, rode:

```sh
bash install.sh install govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz
```

Por padrão, o comando procura o checksum em `<arquivo.tar.gz>.sha256` na mesma pasta. Use `--sha256 <arquivo.sha256>` para indicar outro arquivo e `--replace` para substituir uma versão já instalada com binário diferente. O instalador confere o checksum, testa o binário via `initialize` e instala em `~/.local/opt/govbr-mcp`, sem Rust e sem sudo. Ele nunca edita a configuração de um cliente. É preciso Linux x86-64 com glibc 2.39 ou mais recente.

A configuração do cliente é um passo separado, opt-in:

```sh
bash install.sh client claude    # Claude Code
bash install.sh client codex     # Codex
bash install.sh client print     # outro cliente stdio: imprime o JSON e não grava nada
```

As opções do comando `client` são:

- `--browse`: ativa a abertura de fichas no [Browse](#browse-da-anomaly-opcional).
- `--pick-cnis`: ativa o [seletor local de PDF](#conferência-local-do-pdf).
- `--automate-cnis`: reservado para a automação planejada; o instalador recusa essa opção na RC3 sem gravar nada.
- `--name <nome>`: define o nome da entrada no cliente. O padrão é `govbr`.
- `--replace`: substitui uma entrada já existente com esse nome.
- `--dry-run`: imprime os comandos sem executá-los.

Depois, rode `bash install.sh doctor`. Ele confere arquitetura, glibc, binário e dependências opcionais sem alterar nada. Reinicie o cliente e confirme que aparecem `search_services`, `open_service` e `guide_cnis`.

### O que esta versão faz hoje

A RC3 é uma base guiada. O agente encontra o serviço, dá o link oficial e conduz as etapas do CNIS uma a uma. Você faz login, responde ao segundo fator e ao consentimento e clica na sua própria aba do navegador. Nada é automatizado no portal autenticado. Com `--browse`, o servidor só abre a página pública do serviço.

Planejado, mas fora da RC3: `--automate-cnis`, opcional, em que o agente dirige o navegador pelo Browse da Anomaly. Essa automação está em desenvolvimento no V1-07, e a documentação dela deve ficar em `docs/automation.md`. O instalador recusa `--automate-cnis` quando o binário instalado não suporta a opção, então a RC3 nunca recebe uma configuração inválida.

### Exemplo: vínculos sem salários

```text
Você: Preciso comprovar meus vínculos de emprego, mas sem mostrar salários.
Agente: [search_services] Encontrei o CNIS.
Agente: [guide_cnis login] Abra https://meu.inss.gov.br/#/login numa aba sua e entre você mesmo. Não me envie senha, código nem CPF.
Você: Entrei.
Agente: [guide_cnis search] Abra Extrato de Contribuições (CNIS) e clique em Baixar Documento. Me avise quando estiver na lista.
Você: Estou na lista.
Agente: [guide_cnis select] Recomendo Vínculos e contribuições. A opção Vínculos, contribuições e remunerações inclui salários. Qual você escolhe?
Você: Vínculos e contribuições.
Agente: Ao escolher, o download começa. Confira nos downloads do navegador e me diga "salvei" quando o PDF estiver salvo.
Você: Salvei.
Agente: [guide_cnis done] Conclusão confirmada por você. Quer conferir o PDF no seletor local?
Você: Sim.
Agente: [cnis_summary] {"status":"recognized","pages":3,"distinct_month_tokens":42}
```

O resultado traz só o status, as páginas e a contagem de referências MM/AAAA. Não traz datas, valores nem texto.

### Browse da Anomaly (opcional)

O Browse é instalado separadamente, pelo repositório [anomalyco/browse](https://github.com/anomalyco/browse). O comando `browse` precisa estar no PATH do cliente MCP. Você confere a conexão rodando `browse status`. O instalador só verifica a presença do comando (`command -v browse`); nunca executa o Browse nem o ativa sozinho. A abertura de fichas é opt-in: `bash install.sh client claude --browse` (ou `codex`).

## Instalar o binário (Linux x86-64)

Este é o caminho manual, alternativa ao instalador. Requisitos:

- Linux x86-64 com glibc 2.39 ou mais recente. Para ver a versão do seu glibc, rode `ldd --version`; a primeira linha mostra a versão.
- Ubuntu 24.04, Debian 13 e Fedora 40 atendem. Debian 12 (glibc 2.36) e Ubuntu 22.04 (glibc 2.35) não atendem.
- Nenhum Rust ou Cargo é necessário para executar o binário.
- Um cliente MCP que execute servidores por stdio.

### Instalação manual

Os links abaixo apontam para a página de releases do repositório `p4cs-974/govbr-mcp`, com a tag `v1.0.0-rc.3` marcada como pré-lançamento. Essa release ainda não foi publicada, então os links devolvem erro 404. Por enquanto, o mantenedor entrega os dois arquivos diretamente. Baixe-os para a mesma pasta:

```sh
curl -fLO https://github.com/p4cs-974/govbr-mcp/releases/download/v1.0.0-rc.3/govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz
curl -fLO https://github.com/p4cs-974/govbr-mcp/releases/download/v1.0.0-rc.3/govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz.sha256
sha256sum -c govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz.sha256
```

A saída deve terminar com `OK`. Se aparecer `FAILED` ou qualquer outra coisa, não instale.

Extraia o pacote, instale o binário na pasta da versão e aponte `current` para ela:

```sh
tar -xzf govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu.tar.gz
install -Dm755 govbr-mcp-1.0.0-rc.3-x86_64-unknown-linux-gnu/govbr-mcp ~/.local/opt/govbr-mcp/1.0.0-rc.3/govbr-mcp
ln -sfn 1.0.0-rc.3 ~/.local/opt/govbr-mcp/current
```

No cliente MCP, use o caminho absoluto `~/.local/opt/govbr-mcp/current/govbr-mcp`. `~` não é expandido em arquivos JSON de configuração, então escreva o caminho completo. Como o caminho passa por `current`, uma atualização troca só o link. Com o usuário `voce`, o exemplo fica assim:

```json
{
  "mcpServers": {
    "govbr": {
      "command": "/home/voce/.local/opt/govbr-mcp/current/govbr-mcp",
      "args": []
    }
  }
}
```

No OpenCode, o servidor fica em `mcp.servers` e `command` é uma lista:

```json
{
  "$schema": "https://opencode.ai/config.json",
  "mcp": {
    "servers": {
      "govbr": {
        "type": "local",
        "command": ["/home/voce/.local/opt/govbr-mcp/current/govbr-mcp"]
      }
    }
  }
}
```

Com `--pick-cnis`, o cliente também precisa de um tempo limite maior. Veja [Tempo, privacidade e limites](#tempo-privacidade-e-limites).

Em outros clientes, o formato da configuração muda. O que não muda é o caminho absoluto no campo do comando.

Reinicie o cliente MCP. Depois confirme que aparecem `search_services`, `open_service` e `guide_cnis`. Com `--pick-cnis` ou `--cnis-pdf`, aparece também `cnis_summary`.

### Instalação pelo GitHub (futura)

**Ainda não funciona.** Nenhuma release foi publicada no GitHub. Quando houver uma release privada, rode `gh auth login` e depois `bash install.sh github v<versão> [--repo <dono/repo>] [--replace]`. O repositório padrão é `p4cs-974/govbr-mcp`, `--replace` substitui uma versão já instalada com outro binário e o script não guarda tokens.

## Dependências opcionais

O servidor funciona sem nenhuma destas dependências. Busca, link e guia do CNIS não usam programas externos.

| Recurso | O que instalar | Sem a dependência |
|---|---|---|
| Abrir a ficha no Browse (`--browse`) | `browse` no PATH do cliente | `open_service` devolve `opened: false` e o link oficial. O link também volta se o Browse não responder em 20 s. |
| Escolher o PDF no seletor (`--pick-cnis`) | `zenity`, `pdftotext` (pacote poppler-utils) e um ambiente gráfico com `DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY` preenchido | Sem ambiente gráfico: `no_desktop`. Sem `zenity`: `picker_missing`. Os dois saem antes de qualquer diálogo. Sem `pdftotext`: o diálogo abre, e só depois da escolha vem `tool_missing`. Instale o poppler-utils antes. |
| Conferir um PDF indicado ao iniciar (`--cnis-pdf`) | `pdftotext` (pacote poppler-utils) | `tool_missing`. O servidor inicia mesmo assim. |

O Browse é o [Browse da Anomaly](https://github.com/anomalyco/browse). Veja a instalação dele no repositório.

## Opções e configuração do cliente

O processo aguarda mensagens MCP por stdio. No cliente MCP, substitua o caminho pelo caminho absoluto do binário.

```text
govbr-mcp [--browse] [--cnis-pdf CAMINHO | --pick-cnis]
```

- `--browse`: abre fichas públicas no Browse. Com essa opção, `open_service` abre a aba sem nova confirmação do servidor. A aba abre quando o agente chama a ferramenta. Veja abaixo.
- `--cnis-pdf CAMINHO`: confere o PDF do CNIS que você indicou ao iniciar o servidor.
- `--pick-cnis`: abre um seletor de arquivos local quando o agente pede a conferência.

`--cnis-pdf` e `--pick-cnis` não podem ser usados juntos. Repetir uma opção também é erro, e `--pick-cnis` não aceita valor. Um valor de `--cnis-pdf` não pode começar com `--`; para um arquivo com esse nome, use `./` antes dele (por exemplo `./--nome.pdf`). Nesses casos o servidor escreve o uso no stderr, não escreve nada no stdout, não lê arquivo e não abre diálogo. Sai com código 2.

No cliente MCP, use um destes `args`:

```json
{
  "mcpServers": {
    "govbr": {
      "command": "/caminho/absoluto/govbr-mcp",
      "args": []
    }
  }
}
```

- Sem conferência de PDF: `"args": []`.
- Com seletor: `"args": ["--pick-cnis"]`.
- Com arquivo fixo: `"args": ["--cnis-pdf", "/home/voce/cnis.pdf"]`.
- Com Browse e seletor: `"args": ["--browse", "--pick-cnis"]`.

Ao receber `initialize`, o servidor responde com `serverInfo.name` igual a `govbr-mcp` e a versão do pacote (nesta release, `1.0.0-rc.3`).

## Remover

`bash install.sh uninstall` remove a versão atual e aponta `current` de volta para `previous`, se existir. `bash install.sh uninstall <versão>` remove uma versão específica. `bash install.sh uninstall --all` apaga a pasta inteira, somente se ela tiver apenas o layout do instalador. Nenhum desses comandos altera a configuração do cliente; ao remover a instalação atual ou total, o script imprime os comandos `claude mcp remove` e `codex mcp remove` para você rodar se quiser apagar a entrada.

Manualmente, apague a entrada do servidor na configuração do cliente, reinicie o cliente e rode `rm ~/.local/opt/govbr-mcp/current` e `rm -r ~/.local/opt/govbr-mcp/1.0.0-rc.3`.

O servidor não cria, não guarda e não lê arquivos próprios. Não há banco de dados nem histórico. Os resultados existem só enquanto o processo roda. Esses passos não removem o Browse, o `zenity` nem o `pdftotext`.

Os passos acima também não apagam o registro de arquivos recentes do GTK. Veja [Tempo, privacidade e limites](#tempo-privacidade-e-limites).

## Voltar à versão anterior

A versão anterior empacotada é a 1.0.0-rc.2, também candidata local e não publicada. Antes de trocar de versão, guarde o `.tar.gz` e o `.sha256` de cada versão instalada, não só a pasta. Não apague a versão anterior até a nova funcionar.

Com o instalador, `bash install.sh rollback` troca `current` com `previous` e testa a versão restaurada. Se `previous` não existir, reinstale a versão anterior a partir do pacote guardado: `bash install.sh install govbr-mcp-1.0.0-rc.2-x86_64-unknown-linux-gnu.tar.gz`.

Manualmente, confira o `.sha256` guardado, instale o binário em `~/.local/opt/govbr-mcp/<versão anterior>/` e rode `ln -sfn <versão anterior> ~/.local/opt/govbr-mcp/current`. A configuração do cliente não muda.

## Encontrar um serviço

1. Peça ao agente "Quero meu extrato de contribuição do INSS". A ferramenta `search_services` recebe `{"query":"Quero meu extrato de contribuição do INSS"}` e busca títulos e expressões cadastradas, ignorando acentos e caixa.
2. Veja quantos resultados voltaram:
   - Um resultado: é o serviço indicado. O agente pode abrir a ficha com `open_service`.
   - Vários resultados: o pedido é ambíguo ou tem mais de um serviço. O agente pergunta qual você quer e não escolhe por você.
   - Lista vazia: o serviço está fora do catálogo ou o pedido está vago demais. O agente diz que não está coberto ou pede para reformular.

   `open_service` aceita um identificador do catálogo, como `{"id":"cnis"}`. Os demais são `cpf`, `fiscal`, `ctps` e `ir`.
3. Siga as instruções na ficha oficial. Digite seus dados e faça login somente no site oficial. Não envie credenciais ao agente.

Por padrão, o servidor devolve o link e as instruções. Com `--browse`, chama apenas `tabs` para abrir a ficha numa nova aba. A aba fica aberta. O servidor não lê o conteúdo da página. Se o Browse falhar ou exceder 20 segundos, use o link. O campo `opened` indica se o Browse confirmou a abertura, sem atestar a conclusão do serviço.

## Baixar o extrato CNIS com o guia

A ferramenta `guide_cnis` devolve uma etapa por vez de uma receita fixa. Ela não abre nem lê páginas. Comece com `{"step":"login"}`.

1. `login`: abra https://meu.inss.gov.br/#/login você mesmo, numa aba sua que o agente não controla. Nunca envie senha, código ou CPF ao agente.
2. `search`: abra **Extrato de Contribuições (CNIS)** ou busque CNIS em **Do que você precisa?**. Clique em **Baixar Documento**.
3. `select`: escolha **Vínculos e contribuições**, **Vínculos, contribuições e remunerações** ou **Contribuições por Ano Civil (a partir de 11/2019)**. A escolha inicia o download. O agente não escolhe o tipo de extrato por você. A opção com remunerações inclui valores de salário.
4. `download`: confira nos downloads do navegador se o PDF foi salvo.
5. `done`: conclusão manual. O guia não verifica nem lê o arquivo. Ele só segue adiante depois que você confirma que o PDF foi salvo. Depois, o agente pergunta se você quer a conferência opcional do PDF (veja abaixo).

Cada resposta traz:

- `instruction`: o que fazer nesta etapa.
- `entry_controls`: rótulos em que basta um para começar a etapa.
- `expected_controls`: rótulos que você deve encontrar na tela, em qualquer ordem.
- `interruptions`: telas que podem surgir no meio da etapa. No login, são o segundo fator (verificação em duas etapas), o consentimento para o Meu INSS usar os dados da sua conta e o consentimento recusado. Você decide nessas telas. O agente não digita código nem autoriza nada no seu lugar.
- `confirm` e `next_step`: a pergunta a ser respondida e a etapa seguinte. O agente avança só depois do seu sim.
- `recovery`: o que fazer quando um controle não aparece (`missing`), há opções parecidas (`ambiguous`), a sessão expira ou a tela de login volta (`session_expired`), ou você quer parar (`cancel`).
- `manual_completion`: `true` só em `done`.

O agente não afirma que o download aconteceu sem a sua confirmação. A ferramenta não guarda estado, então qualquer etapa pode ser repetida.

## Conferência local do PDF

A conferência é opcional e só roda quando você pede. Os dois modos expõem `cnis_summary`, que recebe `{}`. Nenhum modo aceita caminho ou URL vindo do agente.

| | `--cnis-pdf CAMINHO` | `--pick-cnis` |
|---|---|---|
| Quem escolhe o arquivo | O operador, ao iniciar o servidor | Você, num diálogo local em cada chamada |
| Quando o arquivo é lido | Uma vez, antes de o servidor atender | Na chamada, depois que você escolhe |
| Chamada repetida | Devolve o mesmo resumo | Abre outro diálogo; nenhum resultado anterior é reaproveitado |

### Modo pré-carregado: `--cnis-pdf CAMINHO`

O servidor lê o arquivo uma vez, antes de atender, com o `pdftotext` instalado (pacote poppler-utils). Guarda só o resumo, nunca o texto.

A ferramenta devolve um destes formatos:

- `{"status":"recognized","pages":N,"distinct_month_tokens":M}` quando o texto tem "CNIS" e também "Extrato Previdenciário" ou "Cadastro Nacional de Informações Sociais". `M` conta os tokens MM/AAAA distintos e isolados. Não é a quantidade de contribuições.
- `{"status":"unrecognized"}` para outros PDFs, sem mais nada.
- `{"status":"tool_missing"}` quando falta o `pdftotext`.
- `{"status":"failed"}` para arquivo ausente, diretório, arquivo grande demais, PDF inválido ou tempo esgotado.

O resultado não inclui datas, valores, texto ou caminho.

### Modo seletor: `--pick-cnis`

Nada é lido ao iniciar o servidor. Cada chamada de `cnis_summary` abre um diálogo de arquivos (Zenity) na área de trabalho do usuário. O título do diálogo é:

> Escolha o PDF do CNIS. O agente recebe só o reconhecimento, as páginas e a quantidade de referências MM/AAAA. Nenhum texto, valor, data ou caminho é compartilhado.

O modo precisa de `zenity`, de `pdftotext` (poppler-utils) e de uma variável `DISPLAY`, `WAYLAND_DISPLAY` ou `BROADWAY_DISPLAY` com valor. Sem área gráfica, o status é `no_desktop` e nenhum diálogo abre. Sem `zenity`, o status é `picker_missing`, também sem diálogo. Sem `pdftotext`, o diálogo abre normalmente, e só depois da escolha o status vira `tool_missing`. Por isso, instale o poppler-utils antes de usar `--pick-cnis`.

A resposta tem os mesmos campos do modo pré-carregado, mais `message`, em português. Os status `recognized`, `unrecognized`, `tool_missing` e `failed` têm o mesmo sentido. Estes são extras:

- `cancelled`: você fechou ou cancelou o diálogo. Nada foi lido.
- `busy`: já há um diálogo aberto neste servidor. Só um por vez.
- `no_desktop`: não há ambiente gráfico para abrir o diálogo.
- `picker_missing`: o Zenity não está instalado.
- `picker_timeout`: o diálogo ficou aberto além do limite e foi fechado.
- `picker_failed`: o seletor terminou com erro ou devolveu uma resposta inválida.

Cada chamada é uma nova escolha. O servidor não guarda resultado entre chamadas.

## Como recusar ou cancelar

- Você pode dizer não. Nesse caso o agente não chama `cnis_summary` e encerra sem abrir arquivos.
- Se você fechar ou cancelar o diálogo, o status é `cancelled` e nada é lido.
- O cliente pode cancelar a chamada. Nesse caso o diálogo fecha e o seletor fica livre para a próxima chamada. Se o cliente se desconectar com o diálogo aberto, o servidor fecha o diálogo ao sair, em alguns segundos.

## Tempo, privacidade e limites

- O diálogo fica aberto até 120 s. Depois da escolha, a leitura e o `pdftotext` têm 20 s no total. Configure o tempo limite de ferramentas do cliente para pelo menos 150 s.
- No OpenCode 2.5.1, verificado com um diálogo falso:
  - O servidor é lido em `mcp.servers.<nome>`. O formato plano `mcp.<nome>` também carrega. Uma entrada plana com `timeout` em forma de objeto é ignorada, e o log do OpenCode registra um aviso. Um `timeout` numérico na forma plana funciona, mas não está no esquema. Use a forma aninhada.
  - `timeout.execution` está em milissegundos e vale para cada servidor.
  - `~` não é expandido. Use o caminho absoluto.
  - Na primeira vez, `opencode mcp list` pode mostrar "No MCP servers configured". Rode de novo: o servidor aparece como conectado.
  - Com `timeout.execution` de `150000`, um diálogo falso de 10 s concluiu normalmente. Um diálogo real de até 120 s, mais 20 s de leitura, não foi medido aqui. Ao expirar o tempo, o OpenCode cancela a chamada, e o diálogo é fechado.

  ```json
  {
    "$schema": "https://opencode.ai/config.json",
    "mcp": {
      "servers": {
        "govbr": {
          "type": "local",
          "command": ["/home/voce/.local/opt/govbr-mcp/current/govbr-mcp", "--pick-cnis"],
          "timeout": { "execution": 150000 }
        }
      }
    }
  }
  ```
- Na **Codex CLI**, adicione `tool_timeout_sec = 150` na seção `[mcp_servers.govbr]` de `~/.codex/config.toml`, ou no `config.toml` dentro de `$CODEX_HOME`. Se escolheu outro nome com `--name`, troque `govbr` pelo nome configurado. Essa chave foi verificada com a Codex CLI em um `HOME` isolado, onde `codex mcp get govbr` exibe `tool_timeout_sec: 150`.
- No **Claude Code**, defina `MCP_TOOL_TIMEOUT=150000` no ambiente antes de iniciar o cliente. A variável aparece no binário do Claude Code, mas ainda não foi verificada de ponta a ponta em execução real.
- Em uma área de trabalho real, o GTK pode registrar o arquivo escolhido na lista de arquivos recentes (`recently-used.xbel`). O servidor não controla esse registro.
- Aceita só arquivo regular de até 20 MiB. O texto extraído tem limite de 8 MiB.
- O reconhecimento por palavras não comprova origem, titularidade, autenticidade, tempo de contribuição nem direito a benefício. Uma referência MM/AAAA pode aparecer por vários motivos. PDFs digitalizados sem texto podem não ser reconhecidos.

## Compilar a partir do código

Use Rust estável com Cargo. O arquivo `.tool-versions` seleciona o Rust estável para quem usa mise.

```sh
cargo build --locked
./target/debug/govbr-mcp
```

O processo aguarda mensagens MCP por stdio. Para uso normal, instale o binário como descrito em [Instalar o binário](#instalar-o-binário-linux-x86-64). Compilar serve para desenvolver.

## Desenvolver com pouco espaço em disco

O CI (`.github/workflows/ci.yml`) roda formatação, Clippy com `-D warnings`, testes e build de release com `--locked`. Depois empacota o binário com `.github/release/package.sh` e confere o pacote contra `.github/release/allowlist.txt`. O binário de release tem limite de 25 MiB.

O artefato baixado do CI vem num `.zip` que contém o `.tar.gz` e o `.sha256`. Extraia o `.zip` primeiro e só depois rode `sha256sum -c` sobre o `.sha256`. Um empacotamento local recusa árvore com mudanças em relação ao HEAD. `PACKAGE_ALLOW_DIRTY=1` contorna essa checagem só para teste, e o script avisa ao usar. `.github/release/package_test.sh` testa o script com pacotes sintéticos, sem Cargo e sem binário real.

Use `cargo check --locked` para verificar uma edição sem gerar o executável. Rode `cargo test --locked` e `cargo fmt --check` para validar o projeto. Os testes que geram PDF sintético ou usam o `pdftotext` real precisam dele no PATH (`sudo apt install poppler-utils` no Debian e no Ubuntu). Sem ele, esses testes falham. A ausência da ferramenta é coberta por `reports_missing_pdftotext` em `tests/stdio.rs` e por `missing_pdftotext_is_tool_missing` em `tests/document.rs`. Os testes de seletor usam um Zenity falso. O teste com Zenity real está marcado com `#[ignore]` e exige área de trabalho.

O perfil de desenvolvimento mantém compilação incremental e omite informações de depuração. Para investigar com o depurador, use `CARGO_PROFILE_DEV_DEBUG=1 cargo build --locked`. Isso gera artefatos adicionais.

Confira o tamanho com `du -sh target`. Para liberar espaço sem recompilar as dependências, rode `cargo clean -p govbr-mcp` e depois `cargo build --locked`. O primeiro comando também remove o executável local. Reserve `cargo build --release --locked` para distribuição, pois cria outra árvore de compilação.

## Licença

Este projeto usa a licença MIT. Veja [LICENSE](LICENSE).
