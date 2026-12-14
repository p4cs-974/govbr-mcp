use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const LOGIN_URL: &str = "https://meu.inss.gov.br/#/login";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CnisStep {
    Login,
    Search,
    Select,
    Download,
    Done,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Recovery {
    /// O que fazer quando um controle esperado não aparece.
    pub missing: &'static str,
    /// O que fazer quando há mais de um controle parecido.
    pub ambiguous: &'static str,
    /// Sessão expirada ou tela de login de volta no meio da jornada.
    pub session_expired: &'static str,
    /// O usuário quer parar, pausar ou não pode continuar agora.
    pub cancel: &'static str,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Interruption {
    /// Situação descrita em palavras, não um rótulo verificado.
    pub when: &'static str,
    /// O que o agente orienta.
    pub action: &'static str,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StepGuide {
    pub step: CnisStep,
    /// Endereço para o usuário abrir por conta própria. Presente só no login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<&'static str>,
    pub instruction: &'static str,
    /// Basta um destes rótulos para começar a etapa.
    #[serde(skip_serializing_if = "is_empty_list")]
    pub entry_controls: &'static [&'static str],
    /// Rótulos que o usuário deve encontrar na tela para concluir a etapa, em qualquer ordem.
    pub expected_controls: &'static [&'static str],
    /// Telas que podem surgir no meio da etapa.
    #[serde(skip_serializing_if = "is_empty_list")]
    pub interruptions: &'static [Interruption],
    /// Pergunta ao usuário. Avance para next_step só depois de um sim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<CnisStep>,
    pub recovery: Recovery,
    /// true só em done: o usuário concluiu sozinho, o servidor não leu o PDF.
    pub manual_completion: bool,
}

fn is_empty_list<T>(items: &&[T]) -> bool {
    items.is_empty()
}

pub const RECIPE: [StepGuide; 5] = [
    StepGuide {
        step: CnisStep::Login,
        url: Some(LOGIN_URL),
        instruction: "Você abre https://meu.inss.gov.br/#/login numa aba sua, que o agente não controla, e entra com a conta gov.br. Não envie senha, código ou CPF ao agente.",
        entry_controls: &["Entrar com gov.br"],
        expected_controls: &["Do que você precisa?"],
        interruptions: &[
            Interruption {
                when: "A conta gov.br pede o segundo fator, a verificação em duas etapas.",
                action: "Você digita o código só na página do gov.br, nunca aqui. O agente não pede nem aceita o código. Sem acesso ao segundo fator, o agente pausa: a recuperação acontece na conta gov.br, não neste guia.",
            },
            Interruption {
                when: "A gov.br pede consentimento para o Meu INSS usar os dados da sua conta.",
                action: "Você lê a tela e decide. O agente não autoriza nada no seu lugar. Se você autorizar, o agente segue para a próxima etapa.",
            },
            Interruption {
                when: "Consentimento recusado: o Meu INSS não abre.",
                action: "Para continuar, você entra de novo no Meu INSS e autoriza. Se preferir parar, diga isso: o agente encerra sem insistir.",
            },
        ],
        confirm: Some("Você entrou e vê o campo Do que você precisa?"),
        next_step: Some(CnisStep::Search),
        recovery: Recovery {
            missing: "O agente para e não adivinha. Você abre o endereço oficial https://meu.inss.gov.br/ numa aba sua. Se o botão Entrar com gov.br continuar sem aparecer, o agente pede só o texto visível da tela. Não envie captura de tela nem dados pessoais. Se mesmo assim não der, o agente indica a ficha oficial https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis.",
            ambiguous: "O agente usa só Entrar com gov.br e nunca escolhe outro botão pela posição. Se a tela não estiver clara, o agente pede só o texto visível da opção. Não envie captura de tela nem dados pessoais.",
            session_expired: "Se o Meu INSS voltar à tela de login no meio do caminho, você entra de novo em https://meu.inss.gov.br/ numa aba sua e o agente retoma por aqui. Nada foi enviado ao agente.",
            cancel: "Se você parar agora, pode fechar a aba. Nada foi enviado ao agente. Para retomar depois, o agente chama guide_cnis com login.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Search,
        url: None,
        instruction: "Na tela inicial, você abre “Extrato de Contribuições (CNIS)” ou procura CNIS no campo “Do que você precisa?”. Depois, você clica em “Baixar Documento”. Você ainda não escolhe o tipo de extrato: a próxima etapa explica as opções.",
        entry_controls: &["Extrato de Contribuições (CNIS)", "Do que você precisa?"],
        expected_controls: &["Baixar Documento"],
        interruptions: &[],
        confirm: Some("Apareceu a janela “ESCOLHA UMA OPÇÃO” com três tipos de extrato?"),
        next_step: Some(CnisStep::Select),
        recovery: Recovery {
            missing: "O agente para e não adivinha. Se o atalho, o campo de busca ou Baixar Documento não aparecerem, você volta à página inicial do Meu INSS. Se continuar sem aparecer, o agente pede só o texto visível da tela. Não envie captura de tela nem dados pessoais. Se nada mudar, o agente indica a ficha oficial https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis.",
            ambiguous: "Se houver mais de um resultado com CNIS, o agente para, nunca escolhe por posição e pede só o texto visível dos resultados. Não envie captura de tela nem dados pessoais.",
            session_expired: "Se a sessão expirar ou a tela de login voltar, você entra de novo em https://meu.inss.gov.br/ numa aba sua e o agente retoma por login. Nada foi enviado ao agente.",
            cancel: "Se você parar nesta etapa, pode fechar a aba. Nada foi enviado ao agente. Para retomar depois, o agente chama guide_cnis com search, ou com login se a sessão terminou.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Select,
        url: None,
        instruction: "Veja as três opções e escolha você mesmo pelo nome, não pela posição. “Vínculos e contribuições” serve para comprovar vínculos sem valores de salário. “Vínculos, contribuições e remunerações” inclui os valores de salário (remunerações). “Contribuições por Ano Civil (a partir de 11/2019)” mostra a visão anual das contribuições a partir de 11/2019. Se você já disse ao agente que quer um extrato sem valores de salário, a sua opção é “Vínculos e contribuições”: o agente indica essa e não pergunta de novo. Se não, o agente não escolhe por você e espera a sua escolha. Ao escolher, o download começa.",
        entry_controls: &[],
        expected_controls: &[
            "Vínculos e contribuições",
            "Vínculos, contribuições e remunerações",
            "Contribuições por Ano Civil (a partir de 11/2019)",
        ],
        interruptions: &[],
        confirm: Some("Você escolheu o tipo de extrato e iniciou o download?"),
        next_step: Some(CnisStep::Download),
        recovery: Recovery {
            missing: "O agente para e não adivinha. Se alguma opção não aparecer, você volta a Do que você precisa? e digita CNIS de novo. Uma opção com remunerações no nome inclui valores de salário. A página pública usa outros nomes: “Relações Previdenciárias”, “Relações Previdenciárias e Remunerações” e “Ano Civil”. O agente não associa nomes por semelhança: você escolhe. Se o texto esperado mudou, o agente pede só o texto visível da tela. Não envie captura de tela nem dados pessoais. Se nada mudar, o agente indica a ficha oficial https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis.",
            ambiguous: "O agente para quando houver opções parecidas ou um nome repetido e nunca escolhe por posição. O agente pede só o texto visível da opção que você quer. Não envie captura de tela nem dados pessoais.",
            session_expired: "Se a sessão expirar nesta tela, você entra de novo em https://meu.inss.gov.br/ numa aba sua e refaz a busca pelo login. Nada foi escolhido nem enviado ao agente.",
            cancel: "Se você parar sem escolher, nada foi iniciado e pode fechar a aba. Para retomar, o agente chama guide_cnis com select, ou com login se a sessão terminou.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Download,
        url: None,
        instruction: "Confira nos downloads do navegador se o PDF foi salvo. Se aparecer uma caixa para salvar, escolha a pasta e confirme. Não envie o arquivo ao agente.",
        entry_controls: &[],
        expected_controls: &[],
        interruptions: &[],
        confirm: Some("O PDF está salvo no seu computador?"),
        next_step: Some(CnisStep::Done),
        recovery: Recovery {
            missing: "Se o download não começou, você volta ao extrato e procura “Baixar Documento”. Se nada aparecer, o agente para e pede só o texto visível da tela. Não envie captura de tela nem dados pessoais. Último recurso: o agente indica a ficha oficial https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis.",
            ambiguous: "Se houver dois PDFs parecidos, o agente para e pede ao usuário que confira a hora do download e o tipo de extrato escolhido. O agente nunca pede o nome do arquivo nem o arquivo.",
            session_expired: "Se a sessão expirar durante o download, você entra de novo em https://meu.inss.gov.br/ numa aba sua. Um PDF já salvo continua no seu computador: confira a pasta antes de baixar de novo. Nada foi enviado ao agente.",
            cancel: "Se você parar agora, o PDF que já estiver salvo fica no seu computador. Nada foi enviado ao agente. Para retomar, o agente chama guide_cnis com download.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Done,
        url: None,
        instruction: "O agente só segue adiante se o usuário confirmou que o PDF foi salvo. Essa confirmação é do usuário: o govbr-mcp não abriu, não leu nem verificou o PDF, sua origem ou o titular. O agente diz ao usuário que o download foi confirmado por ele, não verificado pelo govbr-mcp. Se o usuário ainda não confirmou, o agente volta à etapa download. Depois, o agente pergunta se o usuário quer uma verificação local opcional: se quiser e cnis_summary estiver listada, o agente chama cnis_summary (com --pick-cnis, abre um diálogo local em que o usuário escolhe o PDF; com --cnis-pdf, usa o arquivo que o operador indicou ao iniciar). Sem essa ferramenta, o operador pode reiniciar o servidor com --pick-cnis ou --cnis-pdf CAMINHO. Se o usuário recusar, o agente encerra sem abrir arquivos.",
        entry_controls: &[],
        expected_controls: &[],
        interruptions: &[],
        confirm: None,
        next_step: None,
        recovery: Recovery {
            missing: "Se o usuário não confirmou que o PDF foi salvo, o agente volta à etapa download. O agente não marca o download como concluído.",
            ambiguous: "Se houver vários PDFs, o agente pede ao usuário que confira a hora do download e o tipo de extrato escolhido. O agente nunca pede o nome do arquivo nem o arquivo.",
            session_expired: "Se a sessão expirar antes de concluir, você entra de novo em https://meu.inss.gov.br/ numa aba sua. Nada foi enviado ao agente.",
            cancel: "Se você preferir parar agora, o agente respeita a decisão. Nada foi enviado ao agente. Um PDF já salvo continua no seu computador.",
        },
        manual_completion: true,
    },
];

pub fn guide(step: CnisStep) -> &'static StepGuide {
    RECIPE
        .iter()
        .find(|g| g.step == step)
        .expect("every step is in the recipe")
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFICIAL_PAGE_URL: &str =
        "https://www.gov.br/pt-br/servicos/emitir-extrato-de-contribuicao-cnis";

    #[test]
    fn only_login_carries_the_official_url() {
        assert_eq!(guide(CnisStep::Login).url, Some(LOGIN_URL));
        assert!(RECIPE[1..].iter().all(|g| g.url.is_none()));
    }

    #[test]
    fn login_step_goes_entry_control_then_expected_control_then_confirm() {
        let login = guide(CnisStep::Login);
        assert_eq!(login.entry_controls, &["Entrar com gov.br"]);
        assert_eq!(login.expected_controls, &["Do que você precisa?"]);
        assert_eq!(
            login.confirm,
            Some("Você entrou e vê o campo Do que você precisa?")
        );
    }

    #[test]
    fn official_page_constant_is_the_catalog_entry() {
        assert_eq!(
            OFFICIAL_PAGE_URL,
            crate::catalog::get(crate::catalog::ServiceId::Cnis).url
        );
    }
}
