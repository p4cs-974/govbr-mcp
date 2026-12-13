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
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct StepGuide {
    pub step: CnisStep,
    /// Endereço para o usuário abrir por conta própria. Presente só no login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<&'static str>,
    pub instruction: &'static str,
    /// Rótulos que o usuário deve encontrar na tela, em qualquer ordem.
    pub expected_controls: &'static [&'static str],
    /// Pergunta ao usuário. Avance para next_step só depois de um sim.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confirm: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<CnisStep>,
    pub recovery: Recovery,
    /// true só em done: o usuário concluiu sozinho, o servidor não leu o PDF.
    pub manual_completion: bool,
}

pub const RECIPE: [StepGuide; 5] = [
    StepGuide {
        step: CnisStep::Login,
        url: Some(LOGIN_URL),
        instruction: "Abra https://meu.inss.gov.br/#/login você mesmo, numa aba sua que o agente não controla, e entre com a conta gov.br. Não envie senha, código ou CPF ao agente.",
        expected_controls: &["Entrar com gov.br"],
        confirm: Some("Você entrou e vê o campo Do que você precisa?"),
        next_step: Some(CnisStep::Search),
        recovery: Recovery {
            missing: "Abra novamente o endereço oficial https://meu.inss.gov.br/ em uma aba sua.",
            ambiguous: "Use apenas Entrar com gov.br. Digite a senha só na página da conta gov.br aberta pelo próprio Meu INSS.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Search,
        url: None,
        instruction: "Abra “Extrato de Contribuições (CNIS)” na tela inicial ou procure CNIS em “Do que você precisa?”. Clique em “Baixar Documento”.",
        expected_controls: &["Do que você precisa?"],
        confirm: Some("Apareceu a janela “ESCOLHA UMA OPÇÃO” com três tipos de extrato?"),
        next_step: Some(CnisStep::Select),
        recovery: Recovery {
            missing: "Volte à página inicial do Meu INSS. Se o campo continuar ausente, saia e entre de novo.",
            ambiguous: "Escolha o resultado que menciona CNIS ou extrato de contribuição.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Select,
        url: None,
        instruction: "Escolha pelo nome, não pela posição. Use “Vínculos e contribuições” para períodos, “Vínculos, contribuições e remunerações” para incluir valores ou “Contribuições por Ano Civil (a partir de 11/2019)” para a visão anual. A escolha inicia o download.",
        expected_controls: &[
            "Vínculos e contribuições",
            "Vínculos, contribuições e remunerações",
            "Contribuições por Ano Civil (a partir de 11/2019)",
        ],
        confirm: Some("Você escolheu o tipo de extrato e iniciou o download?"),
        next_step: Some(CnisStep::Download),
        recovery: Recovery {
            missing: "Se faltar alguma opção, volte a Do que você precisa? e digite CNIS de novo.",
            ambiguous: "Se houver opções parecidas, confirme qual extrato você precisa antes de escolher.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Download,
        url: None,
        instruction: "Confira nos downloads do navegador se o PDF foi salvo. Se aparecer uma caixa para salvar, escolha a pasta e confirme. Não envie o arquivo ao agente.",
        expected_controls: &[],
        confirm: Some("O PDF está salvo no seu computador?"),
        next_step: Some(CnisStep::Done),
        recovery: Recovery {
            missing: "Se o download não começou, volte ao extrato e procure “Baixar Documento”.",
            ambiguous: "Confira o horário do download e o tipo de extrato escolhido.",
        },
        manual_completion: false,
    },
    StepGuide {
        step: CnisStep::Done,
        url: None,
        instruction: "Confirme que o arquivo foi salvo. Esta etapa não verifica nem lê o PDF. Para um resumo local, o operador reinicia o servidor com --cnis-pdf e o agente chama cnis_summary.",
        expected_controls: &[],
        confirm: None,
        next_step: None,
        recovery: Recovery {
            missing: "Se o PDF não abrir, volte à etapa download.",
            ambiguous: "Se houver vários PDFs, guarde o mais recente.",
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

    enum Screen {
        Ready,
        Missing(&'static str),
        Ambiguous(&'static str),
    }

    /// A synthetic screen: the labels a user reports seeing, in any order.
    fn read_screen(step: CnisStep, labels: &[&str]) -> Screen {
        for &control in guide(step).expected_controls {
            match labels.iter().filter(|l| **l == control).count() {
                0 => return Screen::Missing(guide(step).recovery.missing),
                1 => {}
                _ => return Screen::Ambiguous(guide(step).recovery.ambiguous),
            }
        }
        Screen::Ready
    }

    #[test]
    fn replays_from_login_to_done_in_order() {
        let mut step = CnisStep::Login;
        let mut seen = vec![step];
        while let Some(next) = guide(step).next_step {
            assert!(guide(step).confirm.is_some(), "{step:?} advances unasked");
            step = next;
            seen.push(step);
        }
        assert_eq!(seen, RECIPE.map(|g| g.step));
        assert!(guide(CnisStep::Done).manual_completion);
        assert!(RECIPE[..4].iter().all(|g| !g.manual_completion));
    }

    #[test]
    fn select_matches_reordered_screen_by_label() {
        let mut labels = guide(CnisStep::Select).expected_controls.to_vec();
        labels.reverse();
        labels.insert(1, "Sair");
        assert!(matches!(
            read_screen(CnisStep::Select, &labels),
            Screen::Ready
        ));
    }

    #[test]
    fn missing_and_duplicate_controls_route_to_recovery() {
        let missing = read_screen(
            CnisStep::Select,
            &[
                "Contribuições por Ano Civil (a partir de 11/2019)",
                "Vínculos e contribuições",
            ],
        );
        assert!(matches!(missing, Screen::Missing(m) if m.contains("digite CNIS")));

        let twice = ["Do que você precisa?", "Do que você precisa?"];
        let ambiguous = read_screen(CnisStep::Search, &twice);
        assert!(matches!(ambiguous, Screen::Ambiguous(a) if a.contains("CNIS")));
    }

    #[test]
    fn only_login_carries_the_official_url() {
        assert_eq!(guide(CnisStep::Login).url, Some(LOGIN_URL));
        assert!(RECIPE[1..].iter().all(|g| g.url.is_none()));
    }
}
