use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{Json, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::automation::{
    Automation, AutomationParams, AutomationResult, DownloadState, Screen, Status, message,
};
use crate::browse;
use crate::catalog::{self, Service, ServiceId};
use crate::cnis::{self, CnisStep, StepGuide};
use crate::cnis_pdf::Summary;
use crate::picker::{NOTICE, Pick, Picker};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchParams {
    /// Frase em português, por exemplo "certidão negativa" ou "imposto de renda".
    pub query: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenParams {
    /// Identificador do serviço retornado por search_services.
    pub id: ServiceId,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideParams {
    /// Etapa atual: login, search, select, download ou done. Comece por login.
    pub step: CnisStep,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}

#[derive(Serialize, JsonSchema)]
pub struct SummaryResult {
    #[serde(flatten)]
    pub summary: Summary,
}

#[derive(Serialize, JsonSchema)]
pub struct PickResult {
    #[serde(flatten)]
    pub pick: Pick,
    pub message: String,
}

#[derive(Serialize, JsonSchema)]
pub struct SearchResult {
    pub services: Vec<ServiceRecord>,
}

#[derive(Serialize, JsonSchema)]
pub struct ServiceRecord {
    pub id: ServiceId,
    pub title: String,
    pub url: String,
    pub instructions: String,
}

#[derive(Serialize, JsonSchema)]
pub struct OpenResult {
    #[serde(flatten)]
    pub service: ServiceRecord,
    /// true quando a página foi aberta no navegador do usuário.
    pub opened: bool,
    pub message: String,
}

impl From<&Service> for ServiceRecord {
    fn from(s: &Service) -> Self {
        Self {
            id: s.id,
            title: s.title.into(),
            url: s.url.into(),
            instructions: s.instructions.into(),
        }
    }
}

/// How the operator enabled the CNIS PDF check. Off lists no cnis_summary tool.
#[derive(Clone)]
pub enum CnisPdf {
    Off,
    /// --cnis-pdf: the file was read once at startup.
    Preloaded(Summary),
    /// --pick-cnis: one local dialog per call, shared busy flag across clones.
    Picker(Picker),
}

#[derive(Clone)]
pub struct GovBr {
    browse: bool,
    cnis_pdf: CnisPdf,
    automation: Option<Automation>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl GovBr {
    /// Picker mode turns cnis_pick into cnis_summary, with the picker description.
    pub fn new(browse: bool, cnis_pdf: CnisPdf) -> Self {
        Self::with_automation(browse, cnis_pdf, None)
    }

    /// Like `new`, plus optional `--automate-cnis` browser automation (`cnis_automation`).
    pub fn with_automation(
        browse: bool,
        cnis_pdf: CnisPdf,
        automation: Option<Automation>,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        match &cnis_pdf {
            CnisPdf::Off => {
                tool_router.remove_route("cnis_summary");
                tool_router.remove_route("cnis_pick");
            }
            CnisPdf::Preloaded(_) => tool_router.remove_route("cnis_pick"),
            CnisPdf::Picker(_) => {
                tool_router.remove_route("cnis_summary");
                if let Some(mut route) = tool_router.map.remove("cnis_pick") {
                    route.attr.name = "cnis_summary".into();
                    route.attr.description = Some(picker_description().into());
                    tool_router.add_route(route);
                }
            }
        }
        if automation.is_none() {
            tool_router.remove_route("cnis_automation");
        } else if let Some(route) = tool_router.map.get_mut("guide_cnis") {
            route.attr.description = Some(guide_cnis_with_automation_description().into());
        }
        Self {
            browse,
            cnis_pdf,
            automation,
            tool_router,
        }
    }

    /// Busca serviços do gov.br por frase em português, sem diferenciar acentos. Um resultado: é o serviço indicado. Vários: o pedido é ambíguo ou tem mais de um serviço; pergunte ao usuário qual quer e não escolha por ele. Lista vazia: o serviço está fora do catálogo ou o pedido está vago demais; diga que não está coberto ou peça para reformular.
    #[tool]
    async fn search_services(&self, Parameters(p): Parameters<SearchParams>) -> Json<SearchResult> {
        let services = catalog::search(&p.query)
            .into_iter()
            .map(Into::into)
            .collect();
        Json(SearchResult { services })
    }

    /// Mostra como acessar um serviço do gov.br pelo link oficial. Abre a página no navegador apenas quando o operador ativou --browse.
    #[tool]
    async fn open_service(&self, Parameters(p): Parameters<OpenParams>) -> Json<OpenResult> {
        let service = catalog::get(p.id);
        let (opened, message) = if !self.browse {
            (false, format!("Abra manualmente: {}", service.url))
        } else if browse::open(service.url).await {
            (true, "Página aberta em uma nova aba do navegador.".into())
        } else {
            (
                false,
                format!(
                    "Não foi possível abrir o navegador. Abra manualmente: {}",
                    service.url
                ),
            )
        };
        Json(OpenResult {
            service: service.into(),
            opened,
            message,
        })
    }

    /// Guia passo a passo para o usuário baixar o extrato CNIS no Meu INSS, sem acessar a página. Comece por login e só avance para next_step depois que o usuário confirmar a pergunta confirm. Os textos falam com o usuário (você) e chamam o assistente de “o agente”: ao repassar, fale com o usuário em primeira pessoa e não leia os campos ao pé da letra.
    #[tool]
    async fn guide_cnis(&self, Parameters(p): Parameters<GuideParams>) -> Json<&'static StepGuide> {
        Json(cnis::guide(p.step))
    }

    /// Resumo do PDF CNIS que o operador indicou com --cnis-pdf ao iniciar o servidor: reconhecimento, páginas e tokens MM/AAAA distintos. Não devolve datas, valores, texto nem caminho.
    #[tool]
    async fn cnis_summary(
        &self,
        Parameters(NoParams {}): Parameters<NoParams>,
    ) -> Json<SummaryResult> {
        Json(SummaryResult {
            summary: self.preloaded_summary(),
        })
    }

    // Picker mode only: registered as cnis_summary in new(). Dropping the pick future on
    // cancellation closes the dialog (kill_on_drop) and frees the busy flag.
    #[tool]
    async fn cnis_pick(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(NoParams {}): Parameters<NoParams>,
    ) -> Json<PickResult> {
        let pick = match &self.cnis_pdf {
            CnisPdf::Picker(picker) => tokio::select! {
                pick = picker.pick() => pick,
                _ = ctx.ct.cancelled() => Pick::Cancelled,
            },
            _ => Pick::Failed,
        };
        Json(PickResult {
            message: pick.message().into(),
            pick,
        })
    }

    /// Unreachable outside Preloaded: new() removes cnis_summary in the other modes.
    fn preloaded_summary(&self) -> Summary {
        match &self.cnis_pdf {
            CnisPdf::Preloaded(summary) => *summary,
            _ => Summary::Failed,
        }
    }

    /// Ferramenta principal de automação do extrato CNIS no Meu INSS via Anomaly Browse (quando --automate-cnis está ativo). Opera apenas nas origens fixas do Meu INSS e da entrada do gov.br, em uma janela dedicada do govbr-mcp. Não aceita URL, seletor, script, aba nem caminho. Login, 2FA, captcha e consentimento ficam só com o usuário (action start, depois action resume). Na tela de escolha, pergunte ao usuário e nunca escolha por ele; a opção com remunerações exige salary_confirmed=true só após concordância expressa e, mesmo assim, só é clicada depois do Sim do usuário numa confirmação local na tela dele. A janela do govbr-mcp é separada das abas do usuário: a automação não vê nem usa uma aba que ele já tenha aberto, e nessa janela ele pode precisar entrar de novo. Chame action stop quando o usuário tiver o PDF ou pedir para encerrar; com o download sem confirmação, deixe a janela aberta para ele conferir ou clicar sozinho. Não afirma que o download foi salvo no disco; se ele ficar sem confirmação, o usuário confere localmente e não há nova tentativa automática; o cliente MCP deve usar tempo limite de pelo menos 180 s.
    #[tool]
    async fn cnis_automation(
        &self,
        ctx: RequestContext<RoleServer>,
        Parameters(p): Parameters<AutomationParams>,
    ) -> Json<AutomationResult> {
        let result = match &self.automation {
            Some(automation) => tokio::select! {
                res = automation.handle(p) => res,
                _ = ctx.ct.cancelled() => automation.cancelled(),
            },
            None => AutomationResult {
                status: Status::NotStarted,
                screen: Screen::None,
                download: DownloadState::None,
                acted: false,
                message: message(Status::NotStarted),
            },
        };
        Json(result)
    }
}

const BASE_INSTRUCTIONS: &str = "Catálogo fixo de serviços do gov.br. Use search_services para achar o id: com um resultado, use open_service para o link oficial; com vários, pergunte ao usuário qual quer antes de abrir. Para o extrato CNIS, use guide_cnis a partir de login e avance só depois que o usuário confirmar. O agente nunca escolhe o tipo de extrato pelo usuário, nem diz que o download ou a conferência aconteceu, salvo se o usuário ou o resultado da ferramenta disser isso. Se o usuário já pediu sem ambiguidade um extrato sem valores de salário, indique “Vínculos e contribuições” sem perguntar de novo. Use cnis_summary só quando o usuário pedir a conferência opcional e a ferramenta estiver listada.";
const AUTOMATION_INSTRUCTIONS: &str = "Catálogo fixo de serviços do gov.br. Use search_services para achar o id: com um resultado, use open_service para o link oficial; com vários, pergunte ao usuário qual quer antes de abrir. Para o extrato CNIS, use cnis_automation primeiro: comece por action start (ela abre uma janela própria do govbr-mcp, separada das abas do usuário; se ele já estiver no Meu INSS numa aba dele, avise que a automação não usa essa aba e que ele pode precisar entrar de novo na janela nova, ou ofereça guide_cnis para ele seguir na própria aba), devolva ao usuário login, 2FA, captcha e consentimento na janela aberta e chame action resume quando ele terminar; na tela choice_required, siga a mensagem: se o usuário já pediu sem ambiguidade um extrato sem valores de salário, chame action download com vinculos_contribuicoes sem perguntar de novo; se não, explique as três opções e pergunte qual ele quer. Para vinculos_contribuicoes_remuneracoes, explique que inclui valores de salário e só passe salary_confirmed=true depois da concordância expressa dele (nomear a opção não basta); o govbr-mcp ainda pede o Sim dele numa confirmação local antes de clicar. Se o download ficar sem confirmação, peça ao usuário para conferir os downloads e a janela do govbr-mcp, onde o PDF pode ter aberto num visualizador; não repita action download nem use stop e start para tentar de novo. Chame action stop quando o usuário tiver o PDF ou pedir para encerrar; antes disso, deixe a janela aberta para ele conferir ou clicar sozinho. Se uma chamada for cancelada, action status mostra cancelled; não repita o download. Use guide_cnis apenas como guia manual alternativo se o usuário preferir ou se a automação não estiver disponível. O agente nunca escolhe o tipo de extrato pelo usuário, nem diz que o download ou a conferência aconteceu, salvo se o usuário ou o resultado da ferramenta disser isso. Use cnis_summary só quando o usuário pedir a conferência opcional e a ferramenta estiver listada.";

fn guide_cnis_with_automation_description() -> &'static str {
    "Prefira cnis_automation quando estiver listada para conduzir o extrato CNIS no navegador. Use guide_cnis apenas como guia manual alternativo (sem acessar a página) se o usuário preferir ou se a automação não estiver disponível. Comece por login e só avance para next_step depois que o usuário confirmar a pergunta confirm. Os textos falam com o usuário (você) e chamam o assistente de “o agente”: ao repassar, fale com o usuário em primeira pessoa e não leia os campos ao pé da letra."
}

/// Picker-mode description of cnis_summary: the dialog text verbatim, plus when and how to call it.
fn picker_description() -> String {
    format!(
        "Abre um seletor de arquivos local, na área de trabalho do usuário, para a conferência opcional do extrato CNIS. Use somente depois que o usuário pedir essa conferência. Texto do diálogo: {NOTICE} Não aceita caminho nem URL: quem escolhe o arquivo é o usuário. Se ele fechar ou cancelar o diálogo, o status é cancelled e nada é lido. O diálogo pode ficar aberto até 120 s, mais até 20 s de processamento; por isso o tempo limite da chamada no cliente deve ser de pelo menos 150 s. Só um diálogo pode estar aberto por vez; se já houver um, o status é busy. Cada chamada é uma nova escolha: nunca reutilize um resultado anterior. O resultado não comprova origem, titularidade nem autenticidade do PDF."
    )
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for GovBr {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("govbr-mcp", env!("CARGO_PKG_VERSION")))
            .with_instructions(if self.automation.is_some() {
                AUTOMATION_INSTRUCTIONS.to_string()
            } else {
                BASE_INSTRUCTIONS.to_string()
            })
    }
}
