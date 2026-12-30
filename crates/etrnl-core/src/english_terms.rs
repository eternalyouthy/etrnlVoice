use std::collections::HashMap;
use std::sync::OnceLock;

/// Compact high-value English terms fed into TinyASR shallow-fusion context biasing
/// when dictating in Russian or Ukrainian.
pub const CORE_ASR_HINTS: &str =
    "GitHub GitLab Claude OpenAI ChatGPT Gemini DeepSeek Docker Linux Windows macOS \
     Telegram Discord YouTube Figma Notion Obsidian Python TypeScript JavaScript \
     React Tauri Rust Whisper Wispr Spokenly API SDK CLI GPU CPU VRAM LLM ASR \
     pull request code review default custom fabric details commit branch merge deploy";

struct TermEntry {
    replacement: &'static str,
    preserve_case: bool,
}

/// Multi-word phrases matched greedily before single-word lookups (up to 3 words).
const PHRASE_MAP: &[(&[&str], &str, bool)] = &[
    // Dev & Git workflows
    (&["пул", "реквест"], "pull request", true),
    (&["пулл", "реквест"], "pull request", true),
    (&["пул", "запрос"], "pull request", true),
    (&["пулл", "запрос"], "pull request", true),
    (&["мердж", "реквест"], "merge request", true),
    (&["мёрдж", "реквест"], "merge request", true),
    (&["код", "ревью"], "code review", true),
    (&["код", "ривью"], "code review", true),
    (&["опен", "сорс"], "open source", true),
    (&["опен", "соурс"], "open source", true),
    (&["вайб", "кодинг"], "vibe coding", true),
    (&["фулл", "стек"], "full stack", true),
    (&["фул", "стек"], "full stack", true),
    (&["фулл", "стэк"], "full stack", true),
    (&["фул", "стэк"], "full stack", true),
    (&["фронт", "энд"], "front end", true),
    (&["бэк", "энд"], "back end", true),
    (&["бэк", "енд"], "back end", true),
    (&["тек", "стек"], "tech stack", true),
    (&["тех", "стек"], "tech stack", true),
    (&["дарк", "мод"], "dark mode", true),
    (&["лайт", "мод"], "light mode", true),
    (&["сайд", "проект"], "side project", true),
    (&["пет", "проект"], "pet project", true),
    (&["лендинг", "пейдж"], "landing page", true),
    (&["юз", "кейс"], "use case", true),
    (&["юс", "кейс"], "use case", true),
    (&["эдж", "кейс"], "edge case", true),
    (&["бест", "практисес"], "best practices", true),
    (&["рил", "тайм"], "real time", true),
    (&["реал", "тайм"], "real time", true),
    (&["хот", "релоад"], "hot reload", true),
    (&["юнит", "тест"], "unit test", true),
    (&["софт", "скиллс"], "soft skills", true),
    (&["софт", "скилс"], "soft skills", true),
    (&["хард", "скиллс"], "hard skills", true),
    (&["хард", "скилс"], "hard skills", true),
    (&["драг", "энд", "дроп"], "drag and drop", true),
    (&["копи", "пейст"], "copy paste", true),
    (&["плаг", "энд", "плей"], "plug and play", true),
    (&["эрли", "аксесс"], "early access", true),
    (&["гит", "пул"], "git pull", true),
    (&["гит", "пуш"], "git push", true),
    (&["гит", "коммит"], "git commit", true),
    (&["гит", "комит"], "git commit", true),
    (&["гит", "мердж"], "git merge", true),
    (&["гит", "клон"], "git clone", true),
    (&["гит", "статус"], "git status", true),
    (&["гит", "чекаут"], "git checkout", true),
    (&["гит", "рибейз"], "git rebase", true),
    (&["гит", "ребейз"], "git rebase", true),
    (&["гит", "бранч"], "git branch", true),
    (&["гит", "дифф"], "git diff", true),
    // Products & brands
    (&["чат", "гпт"], "ChatGPT", false),
    (&["чат", "джипити"], "ChatGPT", false),
    (&["чат", "гпд"], "ChatGPT", false),
    (&["вс", "код"], "VS Code", false),
    (&["ви", "эс", "код"], "VS Code", false),
    (&["вижуал", "студио"], "Visual Studio", false),
    (&["гугл", "хром"], "Google Chrome", false),
    (&["гугл", "драйв"], "Google Drive", false),
    (&["гугл", "докс"], "Google Docs", false),
    (&["гугл", "шитс"], "Google Sheets", false),
    (&["гугл", "плей"], "Google Play", false),
    (&["апп", "стор"], "App Store", false),
    (&["ап", "стор"], "App Store", false),
    (&["виспер", "флоу"], "Wispr Flow", false),
    (&["виспр", "флоу"], "Wispr Flow", false),
    (&["этёрнал", "войс"], "etrnlVoice", false),
    (&["этернал", "войс"], "etrnlVoice", false),
    (&["эй", "пи", "ай"], "API", false),
    // Common spoken English expressions
    (&["бай", "зе", "вей"], "by the way", true),
    (&["фор", "рил"], "for real", true),
    (&["ноу", "кэп"], "no cap", true),
    (&["лоу", "ки"], "low key", true),
    (&["хай", "ки"], "high key", true),
    (&["май", "бэд"], "my bad", true),
    (&["фэйр", "инаф"], "fair enough", true),
    (&["мэйкс", "сенс"], "makes sense", true),
    (&["степ", "бай", "степ"], "step by step", true),
    (&["гейм", "чейнджер"], "game changer", true),
    (&["рэд", "флаг"], "red flag", true),
    (&["ред", "флаг"], "red flag", true),
    (&["грин", "флаг"], "green flag", true),
    (&["фром", "скретч"], "from scratch", true),
];

/// Brands, platforms, languages, frameworks, and acronyms (always canonical casing).
const PROPER_WORD_MAP: &[(&str, &str)] = &[
    // Dev & AI platforms
    ("гитхаб", "GitHub"),
    ("гитхабе", "GitHub"),
    ("гитхаба", "GitHub"),
    ("гитлаб", "GitLab"),
    ("битбакет", "Bitbucket"),
    ("гит", "Git"),
    ("клод", "Claude"),
    ("клауд", "Claude"),
    ("антропик", "Anthropic"),
    ("опенэйай", "OpenAI"),
    ("опенаи", "OpenAI"),
    ("чатгпт", "ChatGPT"),
    ("чатджипити", "ChatGPT"),
    ("джемини", "Gemini"),
    ("гемини", "Gemini"),
    ("дипсик", "DeepSeek"),
    ("квен", "Qwen"),
    ("мистраль", "Mistral"),
    ("перплексити", "Perplexity"),
    ("миджорни", "Midjourney"),
    ("копайлот", "Copilot"),
    ("копилот", "Copilot"),
    ("спокенли", "Spokenly"),
    ("виспр", "Wispr"),
    // Systems & hardware
    ("докер", "Docker"),
    ("кубернетес", "Kubernetes"),
    ("линукс", "Linux"),
    ("убунту", "Ubuntu"),
    ("дебиан", "Debian"),
    ("виндовс", "Windows"),
    ("виндоус", "Windows"),
    ("макос", "macOS"),
    ("айос", "iOS"),
    ("андроид", "Android"),
    ("айфон", "iPhone"),
    ("айпад", "iPad"),
    ("макбук", "MacBook"),
    ("эирподс", "AirPods"),
    ("аирподс", "AirPods"),
    ("эппл", "Apple"),
    ("эпл", "Apple"),
    ("гугл", "Google"),
    ("майкрософт", "Microsoft"),
    ("амазон", "Amazon"),
    ("энвидиа", "NVIDIA"),
    ("нвидиа", "NVIDIA"),
    ("нвидия", "NVIDIA"),
    ("директх", "DirectX"),
    ("опенгл", "OpenGL"),
    // Apps & services
    ("телеграм", "Telegram"),
    ("телеграмм", "Telegram"),
    ("дискорд", "Discord"),
    ("ютуб", "YouTube"),
    ("ютюб", "YouTube"),
    ("твич", "Twitch"),
    ("тикток", "TikTok"),
    ("инстаграм", "Instagram"),
    ("твиттер", "Twitter"),
    ("реддит", "Reddit"),
    ("линкедин", "LinkedIn"),
    ("ватсап", "WhatsApp"),
    ("вотсап", "WhatsApp"),
    ("слэк", "Slack"),
    ("ноушн", "Notion"),
    ("обсидиан", "Obsidian"),
    ("фигма", "Figma"),
    ("фигме", "Figma"),
    ("канва", "Canva"),
    ("джира", "Jira"),
    ("трелло", "Trello"),
    ("конфлюенс", "Confluence"),
    ("спотифай", "Spotify"),
    ("нетфликс", "Netflix"),
    ("стим", "Steam"),
    ("плейстейшн", "PlayStation"),
    ("иксбокс", "Xbox"),
    ("нинтендо", "Nintendo"),
    ("вскод", "VS Code"),
    // Languages & frameworks (never map Russian homographs like "питон" or "электрон")
    ("пайтон", "Python"),
    ("тайпскрипт", "TypeScript"),
    ("джаваскрипт", "JavaScript"),
    ("ноджс", "Node.js"),
    ("реакт", "React"),
    ("некстджс", "Next.js"),
    ("свелт", "Svelte"),
    ("ангуляр", "Angular"),
    ("тейлвинд", "Tailwind"),
    ("вебпак", "Webpack"),
    ("таури", "Tauri"),
    ("флаттер", "Flutter"),
    ("котлин", "Kotlin"),
    ("голанг", "Golang"),
    ("постгрес", "Postgres"),
    ("постгрескюэль", "PostgreSQL"),
    ("мускул", "MySQL"),
    ("скьюлайт", "SQLite"),
    ("редис", "Redis"),
    ("монгодб", "MongoDB"),
    ("супабейз", "Supabase"),
    ("файрбейз", "Firebase"),
    ("клаудфлэр", "Cloudflare"),
    ("клаудфлар", "Cloudflare"),
    ("версель", "Vercel"),
    ("нетлифай", "Netlify"),
    ("энжинкс", "Nginx"),
    ("графана", "Grafana"),
    ("терраформ", "Terraform"),
    // Games
    ("майнкрафт", "Minecraft"),
    ("валорант", "Valorant"),
    ("фортнайт", "Fortnite"),
    ("роблокс", "Roblox"),
    ("овервотч", "Overwatch"),
    ("геншин", "Genshin"),
    ("киберпанк", "Cyberpunk"),
    // Acronyms & technical nouns
    ("апи", "API"),
    ("сдк", "SDK"),
    ("юай", "UI"),
    ("юикс", "UX"),
    ("гпу", "GPU"),
    ("цпу", "CPU"),
    ("нпу", "NPU"),
    ("врам", "VRAM"),
    ("ссд", "SSD"),
    ("хдд", "HDD"),
    ("фпс", "FPS"),
    ("дпи", "DPI"),
    ("хдр", "HDR"),
    ("ргб", "RGB"),
    ("юсб", "USB"),
    ("блютуз", "Bluetooth"),
    ("вайфай", "Wi-Fi"),
    ("впн", "VPN"),
    ("днс", "DNS"),
    ("сш", "SSH"),
    ("джсон", "JSON"),
    ("джейсон", "JSON"),
    ("ямл", "YAML"),
    ("томл", "TOML"),
    ("хтмл", "HTML"),
    ("цсс", "CSS"),
    ("свг", "SVG"),
    ("пдф", "PDF"),
    ("вебп", "WebP"),
    ("вебвью", "WebView"),
    ("вебассембли", "WebAssembly"),
    ("васм", "WASM"),
    ("симд", "SIMD"),
    ("юникод", "Unicode"),
    ("вебсокет", "WebSocket"),
    ("графкюэль", "GraphQL"),
    ("редми", "README"),
    ("гитигнор", ".gitignore"),
    ("дотенв", ".env"),
    ("опенсорс", "open source"),
    ("вайбкодинг", "vibe coding"),
];

/// Bare English loanwords commonly spoken verbatim inside Russian/Ukrainian sentences.
/// Russian-inflected variants (e.g. "дефолтный", "пушить", "ларпить", "мемить") are never matched.
const COMMON_WORD_MAP: &[(&str, &str)] = &[
    // High-frequency spoken English words
    ("детейлс", "details"),
    ("детейлз", "details"),
    ("детейс", "details"),
    ("дитейлс", "details"),
    ("дитейлз", "details"),
    ("дитейс", "details"),
    ("фэбрик", "fabric"),
    ("фебрик", "fabric"),
    ("дефолт", "default"),
    ("дифолт", "default"),
    ("кастом", "custom"),
    ("литерали", "literally"),
    ("литералли", "literally"),
    ("экчуали", "actually"),
    ("экшуали", "actually"),
    ("бейсикли", "basically"),
    ("обвиосли", "obviously"),
    ("вотэвер", "whatever"),
    ("вотевер", "whatever"),
    ("энивей", "anyway"),
    ("асап", "ASAP"),
    ("бтв", "BTW"),
    ("имо", "IMO"),
    ("тбх", "TBH"),
    ("афк", "AFK"),
    ("омг", "OMG"),
    ("втф", "WTF"),
    ("роаст", "roast"),
    ("флекс", "flex"),
    ("чилл", "chill"),
    ("чил", "chill"),
    ("хайп", "hype"),
    ("токсик", "toxic"),
    ("нуб", "noob"),
    ("рилс", "reels"),
    ("рилз", "reels"),
    ("шортс", "shorts"),
    ("рандом", "random"),
    ("респект", "respect"),
    // Engineering & UI terms
    ("бэкенд", "backend"),
    ("бекенд", "backend"),
    ("фронтенд", "frontend"),
    ("фулстек", "fullstack"),
    ("фуллстек", "fullstack"),
    ("фулстэк", "fullstack"),
    ("фуллстэк", "fullstack"),
    ("девопс", "devops"),
    ("коммит", "commit"),
    ("комит", "commit"),
    ("бранч", "branch"),
    ("бренч", "branch"),
    ("мердж", "merge"),
    ("мёрдж", "merge"),
    ("рибейз", "rebase"),
    ("ребейз", "rebase"),
    ("чекаут", "checkout"),
    ("стэш", "stash"),
    ("стеш", "stash"),
    ("хотфикс", "hotfix"),
    ("роллбек", "rollback"),
    ("ролбек", "rollback"),
    ("роллбэк", "rollback"),
    ("ролбэк", "rollback"),
    ("деплой", "deploy"),
    ("диплой", "deploy"),
    ("эндпоинт", "endpoint"),
    ("пейлоад", "payload"),
    ("пэйлоад", "payload"),
    ("мидлвэр", "middleware"),
    ("мидлвар", "middleware"),
    ("миддлвар", "middleware"),
    ("колбэк", "callback"),
    ("колбек", "callback"),
    ("вебхук", "webhook"),
    ("локалхост", "localhost"),
    ("фолбэк", "fallback"),
    ("фолбек", "fallback"),
    ("таймаут", "timeout"),
    ("бенчмарк", "benchmark"),
    ("лейтенси", "latency"),
    ("латенси", "latency"),
    ("пайплайн", "pipeline"),
    ("воркфлоу", "workflow"),
    ("роудмап", "roadmap"),
    ("роадмап", "roadmap"),
    ("фидбек", "feedback"),
    ("фидбэк", "feedback"),
    ("оверлей", "overlay"),
    ("хоткей", "hotkey"),
    ("шорткат", "shortcut"),
    ("дропдаун", "dropdown"),
    ("тултип", "tooltip"),
    ("паддинг", "padding"),
    ("пэддинг", "padding"),
    ("марджин", "margin"),
    ("лейаут", "layout"),
    ("лэйаут", "layout"),
    ("шейдер", "shader"),
    ("конфиг", "config"),
    ("маркдаун", "markdown"),
    ("регекс", "regex"),
    ("реджекс", "regex"),
    ("чейнджлог", "changelog"),
    ("ченджлог", "changelog"),
    ("рефактор", "refactor"),
    ("рефакторинг", "refactoring"),
    ("кодбейс", "codebase"),
    ("стейджинг", "staging"),
    ("продакшн", "production"),
    ("продакшен", "production"),
    ("ревью", "review"),
    ("превью", "preview"),
    ("овервью", "overview"),
    ("бэкап", "backup"),
    ("бекап", "backup"),
    ("апдейт", "update"),
    ("апгрейд", "upgrade"),
    ("даунгрейд", "downgrade"),
    ("сетап", "setup"),
    ("онбординг", "onboarding"),
    ("бэклог", "backlog"),
    ("беклог", "backlog"),
    ("стендап", "standup"),
    ("дашборд", "dashboard"),
    ("дэшборд", "dashboard"),
    ("ишью", "issue"),
    ("ишу", "issue"),
    ("тоггл", "toggle"),
    ("тогл", "toggle"),
    ("скролл", "scroll"),
    ("скрол", "scroll"),
    ("ховер", "hover"),
    ("виджет", "widget"),
    ("плагин", "plugin"),
    ("рантайм", "runtime"),
    ("фреймворк", "framework"),
    ("промпт", "prompt"),
    ("дедлайн", "deadline"),
    ("фриланс", "freelance"),
    ("брейнсторм", "brainstorm"),
    ("фетч", "fetch"),
    ("форк", "fork"),
    ("пуш", "push"),
    ("воркспейс", "workspace"),
    ("репо", "repo"),
    ("пулреквест", "pull request"),
];

/// Preceding words that indicate Russian genitive plural ("много фабрик" = factories).
const FABRIC_GENITIVE_CUES: &[&str] = &[
    "много",
    "мало",
    "нет",
    "несколько",
    "этих",
    "наших",
    "ваших",
    "всех",
    "новых",
    "старых",
    "крупных",
    "местных",
    "российских",
    "китайских",
    "американских",
    "немецких",
    "заводов",
    "без",
    "из",
    "от",
    "для",
    "кроме",
    "среди",
    "вокруг",
    "из-за",
    "два",
    "три",
    "четыре",
    "пять",
    "шесть",
    "семь",
    "восемь",
    "девять",
    "десять",
    "десятки",
    "сотни",
    "тысячи",
    "больше",
    "меньше",
    "столько",
    "десятков",
    "сотен",
];

fn word_table() -> &'static HashMap<&'static str, TermEntry> {
    static TABLE: OnceLock<HashMap<&'static str, TermEntry>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = HashMap::with_capacity(PROPER_WORD_MAP.len() + COMMON_WORD_MAP.len());
        for &(k, v) in PROPER_WORD_MAP {
            map.insert(
                k,
                TermEntry {
                    replacement: v,
                    preserve_case: false,
                },
            );
        }
        for &(k, v) in COMMON_WORD_MAP {
            map.entry(k).or_insert(TermEntry {
                replacement: v,
                preserve_case: true,
            });
        }
        map
    })
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '-' || c == '\''
}

fn split_token(raw: &str) -> (&str, &str, &str) {
    let start = raw.find(is_word_char).unwrap_or(raw.len());
    let end = raw
        .rfind(is_word_char)
        .map(|idx| idx + raw[idx..].chars().next().map_or(0, char::len_utf8))
        .unwrap_or(start);
    if start >= end {
        return (raw, "", "");
    }
    (&raw[..start], &raw[start..end], &raw[end..])
}

fn starts_upper(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}

fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len() + 1);
    for up in first.to_uppercase() {
        out.push(up);
    }
    out.push_str(chars.as_str());
    out
}

fn apply_case(replacement: &str, source: &str, preserve_case: bool) -> String {
    if preserve_case && starts_upper(source) {
        capitalize_first(replacement)
    } else {
        replacement.to_string()
    }
}

fn match_phrase(lowers: &[String], i: usize) -> Option<(usize, &'static str, bool)> {
    let mut best: Option<(usize, &'static str, bool)> = None;
    for &(parts, replacement, preserve_case) in PHRASE_MAP {
        let len = parts.len();
        if i + len > lowers.len() {
            continue;
        }
        if best.is_some_and(|(blen, _, _)| len <= blen) {
            continue;
        }
        if parts
            .iter()
            .zip(&lowers[i..i + len])
            .all(|(expected, actual)| *expected == actual.as_str())
        {
            best = Some((len, replacement, preserve_case));
        }
    }
    best
}

fn should_replace_fabric(prev_lower: Option<&str>) -> bool {
    match prev_lower {
        Some(prev) => !FABRIC_GENITIVE_CUES.contains(&prev),
        None => true,
    }
}

/// Restores high-confidence English terms, phrases, brands, and acronyms inside
/// Russian or Ukrainian dictations without touching Russian homographs or inflected words.
pub fn restore_english(text: &str, language: &str) -> String {
    if text.trim().is_empty() || !matches!(language, "ru" | "uk") {
        return text.to_string();
    }

    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    if raw_tokens.is_empty() {
        return text.to_string();
    }

    let parsed: Vec<(&str, &str, &str)> = raw_tokens.iter().map(|t| split_token(t)).collect();
    let lowers: Vec<String> = parsed.iter().map(|(_, core, _)| core.to_lowercase()).collect();
    let table = word_table();

    let mut out_tokens: Vec<String> = Vec::with_capacity(raw_tokens.len());
    let mut i = 0;

    while i < raw_tokens.len() {
        // 1. Greedy multi-word phrase match (only if no punctuation stands between the words).
        if let Some((len, replacement, preserve_case)) = match_phrase(&lowers, i) {
            let internal_break = parsed[i..i + len]
                .windows(2)
                .any(|w| !w[0].2.is_empty() || !w[1].0.is_empty());
            if !internal_break {
                let lead = parsed[i].0;
                let trail = parsed[i + len - 1].2;
                let cased = apply_case(replacement, parsed[i].1, preserve_case);
                out_tokens.push(format!("{lead}{cased}{trail}"));
                i += len;
                continue;
            }
        }

        // 2. Single-word exact match.
        let (lead, core, trail) = parsed[i];
        let lower = lowers[i].as_str();
        let prev_lower = if i > 0 {
            Some(lowers[i - 1].as_str())
        } else {
            None
        };

        if lower == "фабрик" && should_replace_fabric(prev_lower) {
            let cased = apply_case("fabric", core, true);
            out_tokens.push(format!("{lead}{cased}{trail}"));
            i += 1;
            continue;
        }

        if let Some(entry) = table.get(lower) {
            let cased = apply_case(entry.replacement, core, entry.preserve_case);
            out_tokens.push(format!("{lead}{cased}{trail}"));
            i += 1;
            continue;
        }

        out_tokens.push(raw_tokens[i].to_string());
        i += 1;
    }

    out_tokens.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restores_user_fabric_and_details_phrase() {
        let input = "Смотри, какой фабрик, смотря сколько детейс...";
        assert_eq!(
            restore_english(input, "ru"),
            "Смотри, какой fabric, смотря сколько details..."
        );
    }

    #[test]
    fn protects_russian_genitive_factories() {
        let input = "У нас в городе много фабрик и заводов.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn preserves_inflected_russian_anglicisms() {
        let input = "Не надо ларпить, мемить, могать, пушить и дефолтный мем.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn preserves_russian_homographs() {
        let input = "Куда пойдём? Вулкан проснулся. Передвинь курсор в код. Электрон и питон.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn restores_it_phrases_and_brands() {
        assert_eq!(
            restore_english(
                "Запушь ветку на гитхаб и открой пул реквест в вс код.",
                "ru"
            ),
            "Запушь ветку на GitHub и открой pull request в VS Code."
        );
        assert_eq!(
            restore_english(
                "Спроси у чат джипити или клод про тайпскрипт и докер.",
                "ru"
            ),
            "Спроси у ChatGPT или Claude про TypeScript и Docker."
        );
    }

    #[test]
    fn preserves_sentence_case_and_punctuation() {
        assert_eq!(
            restore_english("Детейлс потом, а превью в фигма!", "ru"),
            "Details потом, а preview в Figma!"
        );
    }

    #[test]
    fn punctuation_between_the_words_survives() {
        let input = "Это пул (реквест) в работе.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn leaves_english_mode_untouched() {
        let input = "Checking fabric and details right now.";
        assert_eq!(restore_english(input, "en"), input);
    }
}
