use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{Json, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::browse;
use crate::catalog::{self, Service, ServiceId};
use crate::cnis::{self, CnisStep, StepGuide};
use crate::cnis_pdf::Summary;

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

#[derive(Clone)]
pub struct GovBr {
    browse: bool,
    summary: Option<Summary>,
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl GovBr {
    /// `summary` is the result of the operator's --cnis-pdf; without it cnis_summary is not listed.
    pub fn new(browse: bool, summary: Option<Summary>) -> Self {
        let mut tool_router = Self::tool_router();
        if summary.is_none() {
            tool_router.remove_route("cnis_summary");
        }
        Self {
            browse,
            summary,
            tool_router,
        }
    }

    /// Busca serviços do gov.br por frase em português, sem diferenciar acentos. Retorna os serviços encontrados ou uma lista vazia.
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

    /// Guia passo a passo para o usuário baixar o extrato CNIS no Meu INSS, sem acessar a página. Comece por login e só avance para next_step depois que o usuário confirmar a pergunta confirm.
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
            summary: self.summary.unwrap_or(Summary::Failed),
        })
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for GovBr {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::from_build_env())
            .with_instructions(
                "Catálogo fixo de serviços do gov.br. Use search_services para achar o id e open_service para obter o link oficial e as instruções. Para o extrato CNIS, use guide_cnis a partir de login.",
            )
    }
}
