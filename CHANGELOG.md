# Changelog

## [1.0.0-rc.5] - 2026-12-14

> Pré-lançamento publicado no GitHub em 14/12/2026, com a tag `v1.0.0-rc.5`. Substitui a 1.0.0-rc.4, que não foi publicada.

### Corrigido

- **Atalho do CNIS no portal real:** a automação conta como alvo de clique só controles interativos (botões, links, papéis ARIA de controle, `tabindex` não negativo e rótulos ligados a um controle). Um breadcrumb ou um `h2[tabindex=-1]` com o texto “Extrato de Contribuições (CNIS)” não torna mais o atalho ambíguo (`ambiguous_control`).

### Aceitação ao vivo

- **Primeira execução supervisionada no Meu INSS real (14/12/2026):** na conta do titular, com a janela visível, a automação chegou ao diálogo de opções e baixou `vinculos_contribuicoes` (`download_observed`). Seguem sem verificação ao vivo o caminho de busca, a entrada por banco, QR code e certificado digital, e as opções `vinculos_contribuicoes_remuneracoes` e `contribuicoes_ano_civil`. Veja `docs/automation.md`, seção 7.

### Documentação

- **Tempo limite no Claude Code medido:** no Claude Code 2.1.346, `MCP_TOOL_TIMEOUT` vale tanto no ambiente quanto no bloco `env` de um arquivo de configurações. Com `180000`, uma chamada de 170 s terminou e uma de 200 s foi cancelada aos 180 s. O README e o instalador deixam de dizer que a variável não foi verificada.
- **Termos de uso relidos em 14/12/2026:** `docs/automation.md` §5 agora cita os termos atuais do portal gov.br, da Conta gov.br (versão 4.1, antes ilegível) e a política de privacidade do Meu INSS, todos sem cláusula sobre automação. Também registra que a cláusula de robôs dos termos legados do aplicativo, de vigência incerta, alcançaria a automação.

### Adicionado

- **Aceite automatizado de onboarding (Linux):** laboratório em `tests/acceptance/run.sh` que substitui a validação manual de onboarding por terceiros, executando instalação, `doctor`, registro em clientes, jornada guiada e automatizada do CNIS em portal sintético, seletor de PDF, `rollback` (`--previous`), `uninstall` e checagem de vazamentos em sandbox `bwrap` sem rede, com verificação de invariância das configurações reais do usuário e relatórios em PT-BR (`report.md`) e JSON (`report.json`).

### Segurança e comportamento

- **F1 (confirmação local de salários):** a opção `vinculos_contribuicoes_remuneracoes` só é clicada depois de um Sim seu numa janela local do Zenity na sua tela. `salary_confirmed=true` sozinho não basta. Cada chamada pergunta de novo, nada fica guardado, e a tela de escolha é conferida outra vez antes do clique. Sem Sim, nada é clicado. Novos status: `salary_consent_declined` (Não, janela fechada ou tempo esgotado) e `salary_consent_unavailable` (sem ambiente gráfico, sem Zenity ou falha do diálogo).
- **F2 (sentido das opções):** as descrições de "Vínculos e contribuições", "Vínculos, contribuições e remunerações" e "Contribuições por Ano Civil" ficaram iguais no guia e na automação. Se o usuário já pediu um extrato sem valores de salário, o agente indica "Vínculos e contribuições" sem perguntar de novo.
- **F3 (download não verificado):** o status `download_requested_unverified` agora orienta a conferência local pelo usuário. Não há nova tentativa automática nem `stop` e `start` para repetir o clique.
- **Trava de download por escolha durante o processo:** cada `choice` clicada fica travada na memória do processo mesmo após `stop`, novo `start`, `tab_lost` ou cancelamento, antes de observar a tela ou abrir o Zenity; uma escolha diferente em sessão nova continua permitida, e recusa ou indisponibilidade do Zenity nunca trava a opção.
- **Guarda pré-clique de destino e limpeza `try/finally`:** antes de clicar ou buscar, o script verifica `a[href]`, `area[href]`, `formaction` (incluindo `<label>`/`<button>` associados) e `form.action` contra `document.baseURI` (permitindo placeholders inertes `javascript:void(0)`/`javascript:;` e bloqueando origens externas ou `javascript:` ativos com `untrusted_origin` sem clicar nem travar a escolha); captura de rede e ganchos no DOM são restaurados sempre em `try/finally`.
- **Evidência de download só por anexo:** na rede, contam apenas respostas HTTP `2xx` com `content-disposition: attachment`; visualizadores de PDF inline na própria aba agora resultam em `download_requested_unverified` em vez de falso positivo.
- **`status` sem trava e `cancelled` fiel:** `action: "status"` lê o último snapshot sem esperar chamadas em andamento nem o diálogo do Zenity, sem devolver `busy`; chamadas canceladas pelo cliente passam a registrar/retornar `cancelled` preservando a sessão e a janela abertas, em vez de `stopped`.
- **Detecção de login inicial e trava de navegação por chamada:** `authenticated_seen` só marca sessão autenticada quando não há botão de entrada junto ao conteúdo do portal (`c.entrar == 0`), evitando falso `session_expired` no primeiro login; `resume` agora usa no máximo 4 passos (`MAX_RESUME_STEPS = 4`) e clica no máximo uma vez por chamada em atalho, busca e “Baixar Documento”.
- **Parsing isolado de erros do Browse e recuperação de abertura interrompida:** detecção de perda de aba, timeout, ocupação e bloqueio de navegação ignora linhas `Console:`/`Page:` da página; um `start` cancelado antes de `tabs new` concluir guarda a sessão (`opened: false`) para reabrir no próximo `start` ou `resume` reutilizando o processo do Browse, enquanto timeout de abertura continua mantendo a sessão.
- **Diagnóstico de glibc 2.39 no instalador:** quando o binário falha no smoke test de `initialize`, `scripts/install.sh` agora orienta conferir se o glibc é `2.39` ou mais recente via `<comando> doctor`.
- **`stop` mostra o download encerrado:** `cnis_automation` com `stop` devolve o `download` da sessão fechada, e `status` depois do stop devolve `stopped` com esse mesmo download. Repetir `stop` mantém o download com `acted: false`. O aviso para não repetir o download só aparece quando um download foi pedido.
- **Cancelamento visível no `status`:** quando o cliente cancela uma chamada, a próxima `status` devolve `cancelled` com a tela e o download registrados no cancelamento. Nenhuma resposta tardia é enviada para a chamada cancelada, e uma chamada mais nova não é sobrescrita. Se `download` não for `none`, o clique pode ter acontecido e o download não deve ser repetido.
- **Download sem confirmação e visualizador:** a mensagem de `download_requested_unverified` agora diz que o PDF pode ter aberto num visualizador dentro da janela do `govbr-mcp`. A janela deve ficar aberta até o usuário ter o PDF ou pedir para encerrar.
- **Download já pedido em sessão anterior:** `download_already_requested` também vale para uma escolha pedida numa sessão anterior do mesmo processo. A mensagem manda conferir os downloads e a janela do `govbr-mcp`, e não pedir outro download.
- **Janela própria da automação:** `start` e o `cnis_automation` deixam claro que a automação usa uma janela própria do `govbr-mcp`, separada das abas do usuário. Uma aba que ele já tenha aberto não é usada, e pode ser preciso entrar de novo nessa janela.
- **`guide_cnis` com controles de entrada:** a etapa `login` agora traz `entry_controls` “Entrar com gov.br” e `expected_controls` “Do que você precisa?”. Os textos do guia falam com você e chamam o assistente de “o agente”.

## [1.0.0-rc.4] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, release publicada nem pacote público. Substitui a 1.0.0-rc.3.

### Adicionado

- **V1-07 (`--automate-cnis` / `cnis_automation`, opt-in):** automação opcional do extrato CNIS no Meu INSS via Anomaly Browse em janela isolada (`newWindow: true`, grupo `govbr-mcp-cnis-<pid>`), com `allowedOrigins` fixas (`meu.inss.gov.br` e `sso.acesso.gov.br`), parada obrigatória em login/2FA/captcha/consentimento humanos, confirmação explícita para opções com remunerações (`salary_confirmed`) e observação de download (`download_observed` vs. `download_requested_unverified`). Documentada em `docs/automation.md`.
- **V1-08 (instalador Linux privado):** `scripts/install.sh` empacotado dentro do `.tar.gz` (`0644`) para instalação sem Rust com verificação SHA-256 e `initialize`, `doctor`, `client claude|codex|print` (incluindo `--automate-cnis`), `rollback` e `uninstall`, além de suíte offline `scripts/install_test.sh`.
- **V1-10 (endurecimento, roteamento e CLI):** `docs/automation.md` incluído no pacote (`0644`), suporte a `govbr-mcp --help` / `-h` saindo com código 0, timeout recomendado elevado para **180 s** em `--automate-cnis` e reconciliação de versão/documentação.

### Segurança, escopo e limites (V1-09)

- **Validado apenas em portal sintético local:** `cnis_automation` foi testado com Anomaly Browse 0.4.0 apenas contra portal sintético local e **ainda não foi testado no Meu INSS / gov.br em produção**; diferenças reais de tela acionam parada segura (`unrecognized_screen` / `ambiguous_control`).
- **Somente navegador visível e login humano:** login, 2FA, captcha/hCaptcha e consentimento cabem exclusivamente ao usuário, sem acesso ou contorno por script.
- **Sem autorização expressa de órgãos públicos:** não há autorização expressa de gov.br, INSS, Serpro ou Receita Federal, e a ausência de cláusula proibitiva em um termo não equivale a permissão. Serviços da Receita Federal (`cpf`, `fiscal`, `ir`) não são automatizados (RFB Termo de Uso §7.2.2–§7.2.4, IN RFB nº 2.320/2026, hCaptcha). Operação desassistida, polling/monitoramento, execução em lote, contorno de captcha e armazenamento/repasse de credenciais, cookies ou tokens ficam fora de escopo.

### Pendências antes da publicação

- Aprovação do candidato por Pedro.
- Execução aprovada do laboratório automatizado de aceite de onboarding em Linux (`./tests/acceptance/run.sh` com o pacote verificado e `--previous` para rollback), substituindo a dependência de teste manual por terceiros.
- Aceite conversacional cego em PT-BR no **Claude Agent Sonnet 5.5 High** sobre o binário empacotado via stdio (o OpenCode permanece apenas como compatibilidade opcional de cliente stdio).
- Verificação autenticada por um titular no Meu INSS real (incluindo o fluxo opt-in `--automate-cnis`).
- CI verde no GitHub (`.github/workflows/ci.yml`) para o candidato atual.
- Confirmação de que o relato privado de vulnerabilidades do GitHub está ativo.
- Criação da tag e da release.

## [1.0.0-rc.3] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, release publicada nem pacote público. Substitui a 1.0.0-rc.2.

### Corrigido

- Depois que o cliente cancela uma chamada de `cnis_summary` com `--pick-cnis` enquanto o PDF está sendo processado, inclusive quando expira o tempo limite do próprio cliente (como o `timeout.execution` do OpenCode), o `pdftotext` fechado não fica mais como processo zumbi com o servidor ocioso. Ele é recolhido em instantes. O limite de 20 s de processamento e os demais limites não mudaram.

### Pendências antes da publicação

- Aprovação do candidato por Pedro.
- Instalação do binário por uma segunda pessoa, sem Rust, com a jornada em português e o cancelamento.
- Conversas em linguagem natural no OpenCode.
- Jornada autenticada de um titular no Meu INSS.
- Primeira execução real do CI no GitHub.
- Confirmação de que o relato privado de vulnerabilidades do GitHub está ativo.
- Criação da tag e da release.

## [1.0.0-rc.2] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, release publicada nem pacote público. Substitui a 1.0.0-rc.1.

### Corrigido

- Depois que o cliente cancela uma chamada de `cnis_summary` com `--pick-cnis`, inclusive quando expira o tempo limite do próprio cliente (como o `timeout.execution` do OpenCode), o Zenity fechado não fica mais como processo zumbi com o servidor ocioso. Ele é recolhido em instantes. No limite de 120 s do diálogo, o servidor agora espera o Zenity terminar antes de responder.

### Adicionado

- Licença MIT: arquivo `LICENSE` no pacote e `license` no `Cargo.toml`.
- Ícone `assets/icon.svg` no pacote, para o `README.md` mostrar o ícone também dentro do arquivo.
- Autoteste offline do script de empacotamento (`.github/release/package_test.sh`), executado no CI antes do empacotamento.

### Alterado

- Canal planejado: GitHub Releases de `p4cs-974/govbr-mcp`. Nada foi publicado ainda.
- Plataforma confirmada: Linux x86-64, com glibc 2.39 ou mais recente.
- `.github/release/allowlist.txt` é a única lista de arquivos do pacote. O script copia, confere e recusa o que não estiver nela.

### Pendências antes da publicação

- Aprovação do candidato por Pedro.
- Instalação do binário por uma segunda pessoa, sem Rust, com a jornada em português e o cancelamento.
- Conversas em linguagem natural no OpenCode.
- Jornada autenticada de um titular no Meu INSS.
- Primeira execução real do CI no GitHub.
- Confirmação de que o relato privado de vulnerabilidades do GitHub está ativo.
- Criação da tag e da release.

## [1.0.0-rc.1] - 2026-12-13

> Candidato local, não publicado. Ainda não há tag, pacote público nem licença.

### Adicionado

- Catálogo com cinco serviços do gov.br: CPF, certidão de regularidade fiscal federal, CNIS, Carteira de Trabalho Digital e Meu Imposto de Renda.
- `search_services`: busca por frase em português, sem diferenciar acentos nem caixa. Um resultado indica o serviço. Vários resultados pedem esclarecimento. Nenhum resultado informa que o serviço não está coberto.
- `open_service`: devolve o link oficial. Com `--browse`, abre a ficha pública numa nova aba do Browse, somente quando a ferramenta é chamada.
- `guide_cnis`: guia de cinco etapas (`login`, `search`, `select`, `download`, `done`) para baixar o extrato CNIS no Meu INSS. Não guarda estado entre chamadas e não abre nem lê páginas.
- `cnis_summary` em dois modos: `--cnis-pdf CAMINHO`, com o arquivo indicado ao iniciar, e `--pick-cnis`, com um seletor local em cada chamada. Os dois modos são excludentes. Usar os dois juntos encerra com código 2.
- Cancelamento: se o cliente cancelar a chamada, o diálogo do seletor é fechado. Se o cliente se desconectar, o diálogo também fecha em alguns segundos.
- `serverInfo` com `name` igual a `govbr-mcp` e a versão do pacote.

### Segurança e privacidade

- O servidor não pede nem recebe CPF, senha ou código. O guia manda você fazer login numa aba sua, que o agente não controla.
- Nenhuma ferramenta aceita caminho ou URL vindo do agente. O PDF é indicado por você ao iniciar o servidor ou escolhido por você no seletor.
- Do PDF sai só o resumo: estado do reconhecimento, número de páginas e quantidade de referências MM/AAAA distintas. Não saem texto, datas, valores nem caminho.
- O servidor não lê a pasta de Downloads, não guarda resultados entre chamadas do seletor e não cria arquivos próprios.
- Limites: 20 MiB de arquivo, 8 MiB de texto extraído, 20 s para leitura e `pdftotext`, 120 s de diálogo aberto e 20 s para o Browse.
- O próprio servidor não abre conexões de rede. Executa apenas programas locais: `browse`, `zenity` e `pdftotext`.

### Limitações conhecidas

- Somente Linux x86-64.
- A busca usa expressões cadastradas e pode indicar um serviço vizinho. Caso conhecido: a pergunta "quanto vou pagar de imposto de renda se vender meu carro usado?" devolve Meu Imposto de Renda.
- O reconhecimento por palavras não comprova origem, titularidade, autenticidade, tempo de contribuição nem direito a benefício.
- No modo `--pick-cnis`, o cliente precisa de tempo limite de pelo menos 150 s para a chamada. No OpenCode 2.5.1, isso é `timeout.execution` (em milissegundos) em `mcp.servers.<nome>`.
- Em área de trabalho real, o GTK pode registrar o PDF escolhido em `recently-used.xbel`. O servidor não controla esse registro.
- O guia depende dos rótulos atuais do Meu INSS. Se eles mudarem, o guia pede só o texto visível da tela e indica a ficha oficial.
- Os nomes no portal autenticado podem diferir da ficha pública.
- PDFs digitalizados sem texto podem não ser reconhecidos.

### Pendências antes da publicação

- Licença: decisão do mantenedor. Nenhuma licença foi concedida.
- Canal e plataforma de publicação: ainda não definidos.
- Revisão humana das conversas da jornada, pelo mantenedor (Pedro).
- Instalação do binário por uma segunda pessoa, sem Rust.
- Jornada autenticada de um titular no Meu INSS (login, segundo fator, consentimento e escolha do tipo de extrato): ainda não executada.
- Conversas em linguagem natural no OpenCode: ainda não executadas.
