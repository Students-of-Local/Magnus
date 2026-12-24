//! Match public service descriptions locally against the current USA.gov index.
use super::{SearchHit, US_HELP, hit, terms};
use std::collections::HashSet;

const ORIGIN: &str = "https://www.usa.gov/";
const NS: &str = "http://www.sitemaps.org/schemas/sitemap/0.9";

// English and Spanish terms people use when they don't know an agency's name.
// The live index decides which of these pages can be returned.
#[rustfmt::skip]
const TOPICS: &[(&str, &str, &str)] = &[
    ("avoid-eviction", "Avoid eviction", "evicted notice prevent stop facing landlord"),
    ("bank-credit-complaints", "Bank and credit complaints", "complaint reporting lender accounts bank card dispute"),
    ("benefit-finder", "Find government benefits", "assistance programs eligible eligibility benefits qualify"),
    ("check-tax-status", "Check your tax refund status", "irs track return taxes where refund"),
    ("credit-freeze", "Freeze or unfreeze your credit", "lock frozen thaw fraud alert"),
    ("credit-report-errors", "Dispute a credit report error", "incorrect mistake fix mistakes errors debt dispute inaccurate charges debts"),
    ("credit-reports", "Get a free credit report", "annual copy history bureaus"),
    ("credit-score", "Check your credit score", "fico rating scores"),
    ("earned-income-credit", "Earned income tax credit", "eitc eic"),
    ("emergency-food-assistance", "Emergency food assistance", "hungry pantry bank groceries hunger today"),
    ("emergency-pay-rent", "Emergency help paying rent", "assistance eviction struggling afford past due behind rent overdue pay monthly apartment"),
    ("fafsa", "Apply for federal student aid", "application form financial college fafsa"),
    ("family-leave-act", "Family and medical leave", "fmla parental maternity paternity unpaid"),
    ("federal-tax-extensions", "Request a federal tax filing extension", "taxes irs deadline more time return extend extending postpone"),
    ("financial-aid", "Financial aid and student loans", "college education grants paying tuition school"),
    ("food-stamps", "Apply for food stamps or SNAP benefits", "ebt groceries assistance balance grocery buy"),
    ("help-filing-taxes", "Free help filing taxes", "vita tax federal file preparation prepare return irs tce filing"),
    ("help-with-medical-bills", "Help paying medical bills", "hospital healthcare doctor bill debt expenses costs pay"),
    ("help-with-phone-internet-bills", "Help paying phone and internet bills", "lifeline phone cellphone mobile broadband service discount bill low income"),
    ("help-with-utility-bills", "Help paying utility bills", "bill water gas heating electricity electric overdue shutoff power energy disconnected disconnect shut utilities liheap"),
    ("housing-voucher-section-8", "Housing choice vouchers", "voucher subsidized rental section 8"),
    ("identity-theft", "Report identity theft", "identity stolen fraud impersonation"),
    ("job-discrimination-harassment", "Workplace discrimination and harassment", "retaliation employer work complaints eeoc"),
    ("job-help", "Find a job", "jobs openings employment hiring vacancies career work resume apply hire job listings local"),
    ("job-misclassification", "Employee or independent contractor", "misclassified worker classification employment contractor boss employee 1099"),
    ("job-search", "Find jobs and free training", "employment openings listings"),
    ("job-training", "Free job training", "workforce skills retraining learn vocational careers career apprenticeships courses trained trade apprenticeship retrain reskill certificate"),
    ("laws-and-regulations", "Laws and regulations", "law federal state legislation statutes"),
    ("legal-aid", "Free or low-cost legal help", "lawyer lawyers attorney attorneys legal assistance bono representation advice counsel afford affordable court civil services"),
    ("minimum-wage", "Minimum wage", "hourly rate federal state pay"),
    ("overtime-pay", "Overtime pay", "hours hourly time half 40 extra rate paid working"),
    ("report-safety-violations", "Report unsafe working conditions", "osha workplace job hazard safety equipment protective violations protection"),
    ("school-meals", "School meals for children", "lunch lunches breakfast kids free reduced price"),
    ("student-aid", "Student grants and scholarships", "pell college university tuition scholarship funding grant paying school"),
    ("tenant-rights", "Tenant rights and landlord complaints", "renter complaint landlord renters housing tenants discrimination apartment lease entry repairs deposit"),
    ("unclaimed-money", "Find unclaimed money", "funds property owed missing state lost assets forgotten bank accounts account dormant abandoned"),
    ("unclaimed-tax-refunds", "Missing or unclaimed tax refunds", "irs undelivered check refund lost"),
    ("unemployment-benefits", "Unemployment benefits", "laid off lost job layoff unemployment insurance claim"),
    ("wage-laws", "Wage laws", "employer owes unpaid wages paycheck overtime pay withheld underpaid back earned salary stolen boss paychecks final"),
    ("workers-compensation", "Workers' compensation", "injury injured work job workplace comp hurt accident"),
    ("wrongful-termination", "Wrongful termination", "dismissal fired illegally firing unlawful unfairly"),
    ("es/asistencia-legal-gratis", "Asistencia legal gratis", "abogado abogada abogados gratuita ayuda juridica asesoramiento asesoria bajo costo orientacion consulta economico pagar poco"),
    ("es/averiguar-estado-reembolso-impuestos", "Estado del reembolso de impuestos", "rastrear devolucion irs federal"),
    ("es/ayuda-economica-estudiantes", "Ayuda económica para estudiantes", "beca becas prestamos pagar universidad financiera estudios universitarios estudiar"),
    ("es/ayuda-emergencia-pagar-renta", "Ayuda de emergencia para pagar la renta", "alquiler atrasada arriendo pago atrasado pagar"),
    ("es/ayuda-gastos-medicos", "Ayuda con gastos médicos", "hospital clinica facturas deuda medico pagar"),
    ("es/ayuda-pagar-luz-gas", "Ayuda para pagar la luz y el gas", "electricidad agua servicios factura facturas electrica recibo energia pagar corte cortar"),
    ("es/ayuda-pagar-telefono-internet", "Ayuda para pagar teléfono e internet", "celular servicio movil lifeline factura descuento"),
    ("es/beneficios-desempleo", "Beneficios de desempleo", "perdi trabajo seguro solicitar desempleado desempleada empleo"),
    ("es/buscar-trabajo", "Buscar trabajo", "empleo encontrar empleos vacantes busco conseguir puesto contratar ofertas"),
    ("es/capacitacion-empleo-personas-con-discapacidades", "Capacitación laboral para personas con discapacidades", "discapacidad trabajo formacion oficio cursos aprender"),
    ("es/capacitacion-laboral", "Capacitación laboral", "entrenamiento cursos gratis trabajo formacion profesional oficio aprender curso empleo estudiar profesiones"),
    ("es/clasificacion-erronea-empleados", "Clasificación errónea de empleados", "empleado contratista independiente trabajador trabajo jefe"),
    ("es/comida-gratis-en-escuela", "Comidas escolares para niños", "almuerzo almuerzos comida desayuno hijos escuela comedor escolar gratis"),
    ("es/congelar-credito", "Congelar su crédito", "bloquear descongelar congelamiento fraude congelo congela bloqueo proteger"),
    ("es/conseguir-alimentos-emergencia", "Alimentos de emergencia", "banco alimentos comida gratis hambre despensa"),
    ("es/corregir-errores-informe-credito", "Corregir errores del informe de crédito", "error disputar reporte incorrecto historial"),
    ("es/derechos-inquilinos", "Derechos de los inquilinos", "arrendador propietario casero dueno queja inquilino alquiler vivienda"),
    ("es/despido-injustificado", "Despido injustificado", "despidieron despedido ilegal injustamente causa motivo razon"),
    ("es/despido-terminacion-empleo", "Terminación del empleo", "despidieron despedido trabajo despido fin contrato liquidacion"),
    ("es/evitar-desalojo-de-vivienda", "Evitar el desalojo de vivienda", "dueno propietario arrendador casero desalojar desahucio alquiler renta aviso"),
    ("es/dinero-sin-reclamar", "Dinero sin reclamar", "propiedad fondos perdido olvidado adeudado buscar debo pertenece cobrar cobrado nombre reclamar cuentas"),
    ("es/discriminacion-acoso-represalias", "Discriminación y acoso en el trabajo", "laboral denunciar jefe empleador represalias"),
    ("es/extension-declarar-impuestos", "Pedir una extensión para declarar impuestos", "prorroga solicitud plazo declaracion federal aplazar ampliar mas tiempo"),
    ("es/fafsa-ayuda-federal-estudiantes", "Solicitar ayuda federal para estudiantes", "formulario fafsa universidad presentar solicitud completar llenar"),
    ("es/informes-credito", "Informes de crédito", "gratis informe reporte obtener historial crediticio"),
    ("es/leyes-salarios", "Leyes sobre salarios", "sueldo empleador salario atrasado horas extra trabajo jefe paga pagaron pagan debo deben pago extras"),
    ("es/reportar-riesgos-salud-seguridad-en-trabajo", "Reportar riesgos de seguridad en el trabajo", "denunciar denuncio peligro peligroso inseguro proteccion osha maquinaria accidente"),
    ("es/salario-minimo", "Salario mínimo", "paga pago sueldo hora horas cobrar pagan pagar menos"),
    ("es/solicitar-cupones-alimentos-snap", "Cupones de alimentos SNAP", "comida estampillas tarjeta ebt beneficios comprar"),
    ("es/vivienda-publica", "Vivienda pública", "lista espera solicitar alquiler subsidiado"),
    ("es/wic-asistencia-mujeres-ninos-bebes", "Programa WIC para mujeres, niños y bebés", "embarazada embarazo alimentacion nutricion leche infantes lactancia inscribo"),
];

fn words(text: &str) -> Vec<String> {
    let folded = text
        .to_lowercase()
        .chars()
        .filter_map(|c| {
            Some(match c {
                'á' => 'a',
                'é' => 'e',
                'í' => 'i',
                'ó' => 'o',
                'ú' | 'ü' => 'u',
                'ñ' => 'n',
                '\u{301}' | '\u{303}' | '\u{308}' => return None,
                _ => c,
            })
        })
        .collect::<String>();
    terms(&folded)
}

fn query_terms(mut q: Vec<String>) -> Vec<String> {
    // Remove conversational scaffolding, never parts of a word.
    let ignore = "a about an and are at be by can could do does for find from get got have how i if in is it look looking me my near nearby need of on or that the to want was what when where which who with you your \
        al como con de del donde el en es hay la las lo los mi mis necesito para por puedo que quien se si sin tengo un una y yo";
    q.retain(|w| !ignore.split_whitespace().any(|x| w == x));
    q.sort_unstable();
    q.dedup();
    q
}

fn allowed(path: &str) -> Option<&str> {
    let slug = path.strip_prefix("es/").unwrap_or(path);
    (slug.len() <= 200
        && slug.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        }))
    .then_some(slug)
}

pub(super) fn search(query: &str, body: &str) -> Option<Vec<SearchHit>> {
    let doc = roxmltree::Document::parse_with_options(
        body,
        roxmltree::ParsingOptions {
            nodes_limit: 60_000,
            ..Default::default()
        },
    )
    .ok()?;
    let root = doc.root_element();
    if !root.has_tag_name((NS, "urlset")) {
        return None;
    }
    let full = words(query);
    let q = query_terms(full.clone());
    // Modifiers can break ties, but cannot establish the subject on their own.
    let subject = |w: &str| {
        !matches!(w, "free" | "gratis" | "help" | "ayuda" | "paying" | "pagar")
            && !matches!(w, "apply" | "request" | "solicitar" | "solicito")
            && !matches!(w, "encuentro" | "encontrar" | "conseguir")
    };
    // Both a tax subject and an extension cue are needed. Ordinary filing
    // questions and unrelated requests for more time share the same words.
    let tax = q.iter().any(|w| {
        matches!(
            w.as_str(),
            "tax" | "taxes" | "irs" | "impuesto" | "impuestos"
        )
    });
    let extension = tax
        && (q.iter().any(|w| {
            matches!(
                w.as_str(),
                "extension" | "extensions" | "extend" | "extending" | "postpone"
            ) || matches!(w.as_str(), "prorroga" | "aplazar" | "ampliar")
        }) || full
            .windows(2)
            .any(|pair| pair == ["more", "time"] || pair == ["mas", "tiempo"]));
    let subjects = q.iter().filter(|w| subject(w)).count();
    let mut seen = HashSet::new();
    let mut ranked = Vec::new();
    for row in root.children().filter(|n| n.is_element()) {
        if !row.has_tag_name((NS, "url")) {
            return None;
        }
        let mut locations = row.children().filter(|n| n.has_tag_name((NS, "loc")));
        let loc = locations.next()?;
        if locations.next().is_some() || loc.children().count() != 1 {
            return None;
        }
        let url = loc.text()?;
        let Some(path) = url.strip_prefix(ORIGIN) else {
            continue;
        };
        let Some(slug) = allowed(path) else { continue };
        if !seen.insert(path) {
            continue;
        }
        if matches!(
            path,
            "federal-tax-extensions" | "es/extension-declarar-impuestos"
        ) && !extension
        {
            continue;
        }
        let topic = TOPICS.iter().find(|r| r.0 == path);
        let (_, title, aliases) = topic.copied().unwrap_or(("", slug, ""));
        let title_words = topic.map(|_| words(title)).unwrap_or_default();
        let (mut specific, mut matched, mut primary) = (0, 0, 0);
        for word in &q {
            let named = title_words.contains(word) || slug.split('-').any(|s| s == word);
            if named || aliases.split_ascii_whitespace().any(|s| s == word) {
                matched += 1;
                if subject(word) {
                    specific += 1;
                    primary += usize::from(named);
                }
            }
        }
        if specific == 0 || (matched == 1 && subjects > 1) {
            continue;
        }
        let exact = title_words == full || full.iter().map(String::as_str).eq(slug.split('-'));
        let score = (exact, specific, matched, primary, topic.is_some());
        let label = if topic.is_some() {
            title.to_owned()
        } else {
            slug.replace('-', " ")
        };
        ranked.push((score, label, url));
    }
    ranked
        .sort_unstable_by_key(|(score, title, url)| (std::cmp::Reverse(*score), title.len(), *url));
    if seen.is_empty() {
        return None;
    }
    ranked
        .into_iter()
        .map(|(_, title, url)| {
            let note = if url.starts_with("https://www.usa.gov/es/") {
                "USA.gov · Guía de servicios. Confirme los requisitos con la agencia."
            } else {
                "USA.gov · Service guide. Check requirements with the agency."
            };
            hit(US_HELP, "service", &title, url.into(), note)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Config,
        http::FetchedBody,
        search::{SearchOptions, discovery, meta_search},
    };

    fn index(paths: &[&str]) -> String {
        let rows = paths
            .iter()
            .map(|p| format!("<url><loc>{ORIGIN}{p}</loc></url>"))
            .collect::<String>();
        format!(r#"<urlset xmlns="{NS}">{rows}</urlset>"#)
    }

    #[test]
    fn specific_requests_beat_general_guides() {
        let mut paths: Vec<_> = TOPICS.iter().map(|t| t.0).collect();
        paths.push("veteran-federal-jobs");
        let body = index(&paths);
        for (q, path) in [
            ("my employer owes me wages", "wage-laws"),
            ("find a job", "job-help"),
            ("jobs near me", "job-search"),
            ("freeze my credit for free", "credit-freeze"),
            ("cannot pay a hospital bill", "help-with-medical-bills"),
            ("cómo llenar la FAFSA", "es/fafsa-ayuda-federal-estudiantes"),
            ("I was fired illegally", "wrongful-termination"),
            ("employee or contractor", "job-misclassification"),
            (
                "more time to file my federal taxes",
                "federal-tax-extensions",
            ),
            (
                "WIC para embarazada",
                "es/wic-asistencia-mujeres-ninos-bebes",
            ),
            (
                "Who can help with my overdue electricity bill?",
                "help-with-utility-bills",
            ),
            ("money owed to me", "unclaimed-money"),
            ("I need a free lawyer", "legal-aid"),
            ("apply for federal student aid", "fafsa"),
            ("college scholarships and grants", "student-aid"),
            ("capacitación laboral", "es/capacitacion-laboral"),
            ("CAPACITACION LABORAL", "es/capacitacion-laboral"),
            (
                "¿Dónde encuentro un abogado gratis?",
                "es/asistencia-legal-gratis",
            ),
            ("¿Cómo congelo mi cre\u{301}dito?", "es/congelar-credito"),
            (
                "¿Cómo pido el seguro de desempleo?",
                "es/beneficios-desempleo",
            ),
        ] {
            let rows = search(q, &body).unwrap();
            assert_eq!(rows[0].url, format!("{ORIGIN}{path}"), "{q}");
        }
        for q in [
            "ayuda para pagar",
            "who scored in overtime last night",
            "illegalities",
            "running shoes",
            "free wallpaper",
            "rent a carpet cleaner",
        ] {
            assert!(search(q, &body).unwrap().is_empty(), "{q}");
        }
    }

    #[test]
    fn topic_words_outrank_general_requests_for_help() {
        let body = index(&TOPICS.iter().map(|r| r.0).collect::<Vec<_>>());
        for (q, path) in [
            ("How do I file my taxes?", "help-filing-taxes"),
            ("tax help", "help-filing-taxes"),
            ("me despidieron sin motivo", "es/despido-injustificado"),
            (
                "el dueño me quiere desalojar",
                "es/evitar-desalojo-de-vivienda",
            ),
            ("file for a federal tax extension", "federal-tax-extensions"),
            (
                "ayuda para pagar la universidad",
                "es/ayuda-economica-estudiantes",
            ),
            (
                "ayuda para pagar la renta",
                "es/ayuda-emergencia-pagar-renta",
            ),
            ("ayuda para pagar la luz", "es/ayuda-pagar-luz-gas"),
        ] {
            let hits = search(q, &body).unwrap();
            assert_eq!(hits[0].url, format!("{ORIGIN}{path}"), "{q}");
            if q.contains("universidad") {
                assert!(hits.iter().all(|h| !h.url.contains("pagar-luz")));
            }
        }
    }

    #[test]
    fn distinguish_filing_from_extensions_and_request_verbs_from_subjects() {
        let mut paths = TOPICS.iter().map(|r| r.0).collect::<Vec<_>>();
        paths.extend([
            "unemployment-scams",
            "disaster-unemployment",
            "tax-return-transcripts",
        ]);
        let body = index(&paths);
        for (q, path) in [
            ("How do I file my federal tax return?", "help-filing-taxes"),
            ("filing federal taxes", "help-filing-taxes"),
            ("How do I apply for unemployment?", "unemployment-benefits"),
            ("¿Dónde encuentro un abogado?", "es/asistencia-legal-gratis"),
            ("extend my tax deadline", "federal-tax-extensions"),
            (
                "prórroga para declarar impuestos",
                "es/extension-declarar-impuestos",
            ),
        ] {
            let hits = search(q, &body).unwrap();
            assert_eq!(
                hits.first().map(|h| &h.url),
                Some(&format!("{ORIGIN}{path}")),
                "{q}"
            );
            if path == "help-filing-taxes" {
                assert!(!hits.iter().any(|h| h.url.ends_with("tax-extensions")));
            }
        }
        for unrelated in [
            "how to apply wallpaper",
            "donde encuentro una guitarra",
            "free ice cream",
            "more time to finish homework",
            "extend a homework deadline",
            "más tiempo para estudiar",
        ] {
            assert!(search(unrelated, &body).unwrap().is_empty());
        }
    }

    #[test]
    fn require_a_complete_sitemap_and_exact_destinations() {
        let xml = index(&["legal-aid"]);
        for invalid in [
            xml.replace("urlset", "feed"),
            xml.replace(NS, "wrong"),
            xml.replace("<url>", "<url xmlns=''>"),
            xml.replace("</url>", "<loc>https://www.usa.gov/other</loc></url>"),
            xml.replace("legal-aid", "legal-aid<extra/>"),
            xml.replace("</urlset>", "<url>"),
        ] {
            assert!(search("lawyer", &invalid).is_none());
        }
        let body = index(&[
            "legal-aid?key",
            "legal-aid/",
            "es/../legal-aid",
            "legal--aid",
            "legal-aid#bad",
            "legal%2Daid",
            "legal-aid/path",
            "legal-aid",
            "legal-aid",
        ])
        .replace(
            "</urlset>",
            "<url><loc>https://www.usa.gov.example/other</loc></url></urlset>",
        );
        assert_eq!(search("legal aid", &body).unwrap().len(), 1);
        assert!(search("other", &body).unwrap().is_empty());
        assert!(search("lawyer", &index(&["new-topic"])).unwrap().is_empty());
        assert_eq!(
            search("new topic", &index(&["new-topic"])).unwrap()[0].title,
            "new topic"
        );
    }

    #[tokio::test]
    async fn one_fixed_request_without_terms_or_followups() {
        let opts = SearchOptions {
            sources: vec![US_HELP.into()],
            with_highlights: true,
            ..Default::default()
        };
        let err = meta_search("private-marker", &Config::default(), None, &opts)
            .await
            .unwrap_err();
        assert!(
            matches!(err, crate::error::LssError::InvalidArgument {field, ..} if field == "highlights")
        );
        assert!(discovery::plan(&[US_HELP.into(), "web".into()], "topic").is_err());
        for redirected in [true, false] {
            let mut requests = Vec::new();
            let result = discovery::search(US_HELP, "lawyer", 1, async |url| {
                requests.push(url.clone());
                Ok(FetchedBody {
                    final_url: if redirected {
                        format!("{url}/other")
                    } else {
                        url
                    },
                    status: 200,
                    content_type: "application/xml".into(),
                    bytes: index(&["legal-aid"]).into_bytes(),
                })
            })
            .await;
            assert_eq!(requests, ["https://www.usa.gov/sitemap.xml"]);
            if redirected {
                assert!(result.is_err());
            } else {
                assert_eq!(result.unwrap()[0].url, "https://www.usa.gov/legal-aid");
            }
        }
    }
}
