use std::collections::HashMap;
use std::sync::OnceLock;

/// Compact high-value English terms fed into TinyASR shallow-fusion context biasing
/// when dictating in Russian or Ukrainian.
pub const CORE_ASR_HINTS: &str =
    "GitHub GitLab Claude OpenAI ChatGPT Gemini DeepSeek Docker Linux Windows macOS \
     Telegram Discord YouTube Figma Notion Python TypeScript JavaScript \
     React Tauri Rust Whisper Wispr Spokenly API SDK CLI GPU CPU VRAM LLM ASR \
     pull request code review custom fabric details commit branch merge deploy";

struct TermEntry {
    replacement: &'static str,
    preserve_case: bool,
}

/// Multi-word phrases matched greedily before single-word lookups (up to 3 words).
const PHRASE_MAP: &[(&[&str], &str, bool)] = &[
    // Dev & Git workflows
    (&["пул", "реквест"], "pull request", true),
    (&["пулл", "реквест"], "pull request", true),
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
    (&["черри", "пик"], "cherry-pick", true),
    (&["стек", "трейс"], "stack trace", true),
    (&["стэк", "трейс"], "stack trace", true),
    (&["рейт", "лимит"], "rate limit", true),
    (&["систем", "промпт"], "system prompt", true),
    (&["код", "бейс"], "codebase", true),
    (&["драй", "ран"], "dry run", true),
    (&["хелс", "чек"], "health check", true),
    (&["фича", "флаг"], "feature flag", true),
    (&["лоад", "балансер"], "load balancer", true),
    (&["пулл", "ап"], "pull up", true),
    (&["пул", "ап"], "pull up", true),
    (&["мердж", "конфликт"], "merge conflict", true),
    (&["мёрдж", "конфликт"], "merge conflict", true),
    (&["гит", "стэш"], "git stash", true),
    (&["гит", "стеш"], "git stash", true),
    (&["гит", "фетч"], "git fetch", true),
    (&["гит", "лог"], "git log", true),
    (&["форс", "пуш"], "force push", true),
    (&["релиз", "ноутс"], "release notes", true),
    (&["хот", "фикс"], "hotfix", true),
    (&["код", "стайл"], "code style", true),
    (&["тайп", "скрипт"], "TypeScript", true),
    (&["джава", "скрипт"], "JavaScript", true),
    (&["мемори", "лик"], "memory leak", true),
    (&["рейс", "кондишн"], "race condition", true),
    (&["дед", "лок"], "deadlock", true),
    (&["гарбидж", "коллектор"], "garbage collector", true),
    (&["тред", "пул"], "thread pool", true),
    (&["лейзи", "лоадинг"], "lazy loading", true),
    (&["инфинит", "скролл"], "infinite scroll", true),
    (&["сорс", "код"], "source code", true),
    (&["энд", "ту", "энд"], "end-to-end", true),
    (&["фан", "тюнинг"], "fine-tuning", true),
    (&["файн", "тюнинг"], "fine-tuning", true),
    (&["фью", "шот"], "few-shot", true),
    (&["зеро", "шот"], "zero-shot", true),
    (&["контекст", "виндоу"], "context window", true),
    (&["чейн", "оф", "сот"], "chain of thought", true),
    (&["пруф", "оф", "концепт"], "proof of concept", true),
    (&["тех", "дебт"], "tech debt", true),
    (&["колл", "ту", "экшн"], "call to action", true),
    (&["дип", "линк"], "deep link", true),
    (&["дип", "лёрнинг"], "deep learning", true),
    (&["дип", "лернинг"], "deep learning", true),
    (&["машин", "лёрнинг"], "machine learning", true),
    (&["машин", "лернинг"], "machine learning", true),
    // Names that would otherwise hit a single-word entry
    (&["клод", "моне"], "Клод Моне", false),
    (&["клод", "дебюсси"], "Клод Дебюсси", false),
    (&["жан", "клод"], "Жан-Клод", false),
    // Products & brands
    (&["клод", "код"], "Claude Code", false),
    (&["клауд", "код"], "Claude Code", false),
    (&["клод", "опус"], "Claude Opus", false),
    (&["клод", "соннет"], "Claude Sonnet", false),
    (&["клод", "хайку"], "Claude Haiku", false),
    (&["опен", "эй", "ай"], "OpenAI", false),
    (&["опен", "аи"], "OpenAI", false),
    (&["чат", "джи", "пи", "ти"], "ChatGPT", false),
    (&["хаггинг", "фейс"], "Hugging Face", false),
    (&["стейбл", "дифьюжн"], "Stable Diffusion", false),
    (&["эппл", "пей"], "Apple Pay", false),
    (&["эпл", "пей"], "Apple Pay", false),
    (&["гугл", "пей"], "Google Pay", false),
    (&["гугл", "мапс"], "Google Maps", false),
    (&["премьер", "про"], "Premiere Pro", false),
    (&["афтер", "эффектс"], "After Effects", false),
    (&["анриал", "энджин"], "Unreal Engine", false),
    (&["стим", "дек"], "Steam Deck", false),
    (&["нинтендо", "свитч"], "Nintendo Switch", false),
    (&["контр", "страйк"], "Counter-Strike", false),
    (&["си", "шарп"], "C#", false),
    (&["си", "плюс", "плюс"], "C++", false),
    (&["гитхаб", "экшнс"], "GitHub Actions", false),
    (&["гитхаб", "экшенс"], "GitHub Actions", false),
    (&["гитхаб", "копайлот"], "GitHub Copilot", false),
    (&["гитхаб", "копилот"], "GitHub Copilot", false),
    (&["докер", "компоуз"], "Docker Compose", false),
    (&["докер", "хаб"], "Docker Hub", false),
    (&["андроид", "студио"], "Android Studio", false),
    (&["эндроид", "студио"], "Android Studio", false),
    (&["саблайм", "текст"], "Sublime Text", false),
    (&["гугл", "клауд"], "Google Cloud", false),
    (&["гугл", "календарь"], "Google Calendar", false),
    (&["гугл", "аналитикс"], "Google Analytics", false),
    (&["гугл", "мит"], "Google Meet", false),
    (&["гугл", "транслейт"], "Google Translate", false),
    (&["гугл", "плей", "маркет"], "Google Play", false),
    (&["майкрософт", "тимс"], "Microsoft Teams", false),
    (&["майкрософт", "офис"], "Microsoft Office", false),
    (&["майкрософт", "стор"], "Microsoft Store", false),
    (&["эппл", "вотч"], "Apple Watch", false),
    (&["эпл", "вотч"], "Apple Watch", false),
    (&["эппл", "мьюзик"], "Apple Music", false),
    (&["эпл", "мьюзик"], "Apple Music", false),
    (&["эппл", "ти", "ви"], "Apple TV", false),
    (&["эпл", "ти", "ви"], "Apple TV", false),
    (&["макбук", "эйр"], "MacBook Air", false),
    (&["макбук", "про"], "MacBook Pro", false),
    (&["ютуб", "мьюзик"], "YouTube Music", false),
    (&["ютуб", "шортс"], "YouTube Shorts", false),
    (&["амазон", "прайм"], "Amazon Prime", false),
    (&["тест", "флайт"], "TestFlight", false),
    (&["дэ", "винчи", "резолв"], "DaVinci Resolve", false),
    (&["да", "винчи", "резолв"], "DaVinci Resolve", false),
    (&["адоб", "иллюстратор"], "Adobe Illustrator", false),
    (&["спринг", "бут"], "Spring Boot", false),
    (&["руби", "он", "рейлс"], "Ruby on Rails", false),
    (&["реакт", "нейтив"], "React Native", false),
    (&["тейлвинд", "цсс"], "Tailwind CSS", false),
    (&["нот", "джс"], "Node.js", false),
    (&["нода", "джс"], "Node.js", false),
    (&["ноде", "джс"], "Node.js", false),
    (&["некст", "джс"], "Next.js", false),
    (&["три", "джс"], "Three.js", false),
    (&["вью", "джс"], "Vue.js", false),
    (&["геншин", "импакт"], "Genshin Impact", false),
    (&["лига", "легендс"], "League of Legends", false),
    (&["лиг", "оф", "ледженс"], "League of Legends", false),
    (&["лиг", "оф", "легендс"], "League of Legends", false),
    (&["каунтер", "страйк"], "Counter-Strike", false),
    (&["элден", "ринг"], "Elden Ring", false),
    (&["дарк", "соулс"], "Dark Souls", false),
    (&["ред", "дед", "редемпшн"], "Red Dead Redemption", false),
    (&["рэд", "дэд", "редемпшн"], "Red Dead Redemption", false),
    (&["апекс", "ледженс"], "Apex Legends", false),
    (&["апекс", "легендс"], "Apex Legends", false),
    (&["колл", "оф", "дьюти"], "Call of Duty", false),
    (&["кол", "оф", "дьюти"], "Call of Duty", false),
    (&["эпик", "геймс"], "Epic Games", false),
    (&["иксбокс", "гейм", "пасс"], "Xbox Game Pass", false),
    // Spelled-out acronyms
    (&["эй", "ай"], "AI", false),
    (&["эл", "эл", "эм"], "LLM", false),
    (&["эм", "си", "пи"], "MCP", false),
    (&["джи", "пи", "ти"], "GPT", false),
    (&["джи", "пи", "ю"], "GPU", false),
    (&["си", "пи", "ю"], "CPU", false),
    (&["си", "эл", "ай"], "CLI", false),
    (&["эс", "ди", "кей"], "SDK", false),
    (&["эн", "пи", "эм"], "npm", false),
    (&["си", "ай", "си", "ди"], "CI/CD", false),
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
    (&["эйч", "ти", "эм", "эль"], "HTML", false),
    (&["си", "эс", "эс"], "CSS", false),
    (&["эс", "кью", "эль"], "SQL", false),
    (&["эс", "кью", "эл"], "SQL", false),
    (&["ю", "ар", "эл"], "URL", false),
    (&["ю", "ар", "эль"], "URL", false),
    (&["ви", "пи", "эн"], "VPN", false),
    (&["эс", "эс", "эйч"], "SSH", false),
    (&["эс", "эс", "ди"], "SSD", false),
    (&["ди", "эн", "эс"], "DNS", false),
    (&["ю", "эс", "би"], "USB", false),
    (&["эф", "пи", "эс"], "FPS", false),
    (&["эй", "эс", "ар"], "ASR", false),
    (&["ти", "ти", "эс"], "TTS", false),
    (&["эс", "ти", "ти"], "STT", false),
    (&["эм", "ви", "пи"], "MVP", false),
    (&["кей", "пи", "ай"], "KPI", false),
    (&["эс", "и", "о"], "SEO", false),
    (&["кью", "ар"], "QR", false),
    (&["эй", "би", "тест"], "A/B test", false),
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
    (&["ту", "би", "хонест"], "to be honest", true),
    (&["ай", "донт", "кер"], "I don't care", true),
    (&["ай", "донт", "ноу"], "I don't know", true),
    (&["ю", "ноу"], "you know", true),
    (&["лонг", "стори", "шорт"], "long story short", true),
    (&["эт", "лист"], "at least", true),
    (&["ласт", "бат", "нот", "лист"], "last but not least", true),
    (&["вин", "вин"], "win-win", true),
    (&["фёст", "трай"], "first try", true),
    (&["ферст", "трай"], "first try", true),
    (&["ноу", "вей"], "no way", true),
    (&["вай", "нот"], "why not", true),
    (&["гуд", "джоб"], "good job", true),
    (&["велл", "плейд"], "well played", true),
    (&["вел", "плейд"], "well played", true),
    (&["гуд", "гейм"], "good game", true),
    (&["скилл", "ишью"], "skill issue", true),
    (&["скил", "ишью"], "skill issue", true),
    (&["плот", "твист"], "plot twist", true),
    (&["комфорт", "зон"], "comfort zone", true),
    (&["ворк", "лайф", "баланс"], "work-life balance", true),
    (&["кволити", "оф", "лайф"], "quality of life", true),
    (&["фан", "факт"], "fun fact", true),
    (&["хот", "тейк"], "hot take", true),
    (&["рил", "ток"], "real talk", true),
    (&["трай", "хард"], "tryhard", true),
    (&["спид", "ран"], "speedrun", true),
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
    ("грок", "Grok"),
    ("оллама", "Ollama"),
    ("суно", "Suno"),
    ("элевенлабс", "ElevenLabs"),
    ("лэнгчейн", "LangChain"),
    ("лангчейн", "LangChain"),
    ("ллама", "Llama"),
    ("вллм", "vLLM"),
    ("чатджпт", "ChatGPT"),
    ("чатжпт", "ChatGPT"),
    ("жпт", "GPT"),
    ("дипмайнд", "DeepMind"),
    ("нотбуклм", "NotebookLM"),
    ("комфиюай", "ComfyUI"),
    ("хаггингфейс", "Hugging Face"),
    ("виспер", "Whisper"),
    // Systems & hardware
    ("виндоуз", "Windows"),
    ("айклауд", "iCloud"),
    ("аймак", "iMac"),
    ("самсунг", "Samsung"),
    ("сяоми", "Xiaomi"),
    ("редми", "Redmi"),
    ("хуавей", "Huawei"),
    ("асус", "ASUS"),
    ("леново", "Lenovo"),
    ("интел", "Intel"),
    ("амд", "AMD"),
    ("райзен", "Ryzen"),
    ("радеон", "Radeon"),
    ("джифорс", "GeForce"),
    ("логитек", "Logitech"),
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
    ("эйсер", "Acer"),
    ("эйрподс", "AirPods"),
    ("эйрдроп", "AirDrop"),
    ("эпплвотч", "Apple Watch"),
    ("файрфокс", "Firefox"),
    ("хромиум", "Chromium"),
    ("вижуалстудио", "Visual Studio"),
    ("пауэршелл", "PowerShell"),
    ("павершелл", "PowerShell"),
    ("квалком", "Qualcomm"),
    ("снэпдрагон", "Snapdragon"),
    ("снапдрагон", "Snapdragon"),
    ("распберри", "Raspberry"),
    ("ардуино", "Arduino"),
    ("центос", "CentOS"),
    // Apps & services
    ("фейсбук", "Facebook"),
    ("фэйсбук", "Facebook"),
    ("пинтерест", "Pinterest"),
    ("снэпчат", "Snapchat"),
    ("скайп", "Skype"),
    ("джимейл", "Gmail"),
    ("аутлук", "Outlook"),
    ("эксель", "Excel"),
    ("пауэрпоинт", "PowerPoint"),
    ("фотошоп", "Photoshop"),
    ("дропбокс", "Dropbox"),
    ("пейпал", "PayPal"),
    ("страйп", "Stripe"),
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
    ("фигма", "Figma"),
    ("фигме", "Figma"),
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
    ("тредс", "Threads"),
    ("вайбер", "Viber"),
    ("вотсапп", "WhatsApp"),
    ("ватсапп", "WhatsApp"),
    ("саундклауд", "SoundCloud"),
    ("патреон", "Patreon"),
    ("алиэкспресс", "AliExpress"),
    ("ибэй", "eBay"),
    ("википедиа", "Wikipedia"),
    ("линктри", "Linktree"),
    ("капкат", "CapCut"),
    ("вордпресс", "WordPress"),
    ("шопифай", "Shopify"),
    ("вебфлоу", "Webflow"),
    ("эйртейбл", "Airtable"),
    ("онлифанс", "OnlyFans"),
    ("постман", "Postman"),
    ("битварден", "Bitwarden"),
    ("тимвьюер", "TeamViewer"),
    ("энидеск", "AnyDesk"),
    ("обс", "OBS"),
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
    ("скьюлайт", "SQLite"),
    ("майэскюэль", "MySQL"),
    ("кликхаус", "ClickHouse"),
    ("фастапи", "FastAPI"),
    ("пайторч", "PyTorch"),
    ("пхп", "PHP"),
    ("юнити", "Unity"),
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
    ("джейквери", "jQuery"),
    ("экспрессджс", "Express.js"),
    ("нестджс", "NestJS"),
    ("нуксттджс", "Nuxt"),
    ("бутстрап", "Bootstrap"),
    ("редакс", "Redux"),
    ("ларавель", "Laravel"),
    ("симфони", "Symfony"),
    ("фласк", "Flask"),
    ("нампай", "NumPy"),
    ("пандас", "pandas"),
    ("тензорфлоу", "TensorFlow"),
    ("селениум", "Selenium"),
    ("плейрайт", "Playwright"),
    ("паппетир", "Puppeteer"),
    ("прометеус", "Prometheus"),
    ("дженкинс", "Jenkins"),
    ("ансибл", "Ansible"),
    ("рэббитэмкью", "RabbitMQ"),
    ("эластиксёрч", "Elasticsearch"),
    ("эластиксерч", "Elasticsearch"),
    ("марьядб", "MariaDB"),
    ("мариядб", "MariaDB"),
    ("хаскель", "Haskell"),
    ("сентри", "Sentry"),
    // Games
    ("дота", "Dota"),
    ("сайберпанк", "Cyberpunk"),
    ("майнкрафт", "Minecraft"),
    ("валорант", "Valorant"),
    ("фортнайт", "Fortnite"),
    ("роблокс", "Roblox"),
    ("овервотч", "Overwatch"),
    ("геншин", "Genshin"),
    ("террария", "Terraria"),
    ("скайрим", "Skyrim"),
    ("фоллаут", "Fallout"),
    ("варкрафт", "Warcraft"),
    ("старкрафт", "StarCraft"),
    ("хартстоун", "Hearthstone"),
    ("халфлайф", "Half-Life"),
    ("близзард", "Blizzard"),
    ("юбисофт", "Ubisoft"),
    ("эпикгеймс", "Epic Games"),
    // Acronyms & technical nouns
    ("эйай", "AI"),
    ("ллм", "LLM"),
    ("гпт", "GPT"),
    ("джипити", "GPT"),
    ("мцп", "MCP"),
    ("девопс", "DevOps"),
    ("кьюар", "QR"),
    ("ддос", "DDoS"),
    ("орм", "ORM"),
    ("джвт", "JWT"),
    ("оаус", "OAuth"),
    ("грпс", "gRPC"),
    ("цсв", "CSV"),
    ("иксэмэль", "XML"),
    ("ссл", "SSL"),
    ("тлс", "TLS"),
    ("нфт", "NFT"),
    ("олед", "OLED"),
    ("амолед", "AMOLED"),
    ("эйчдиэмай", "HDMI"),
    ("длсс", "DLSS"),
    ("фср", "FSR"),
    ("биос", "BIOS"),
    ("апи", "API"),
    ("айпи", "IP"),
    ("урл", "URL"),
    ("юрл", "URL"),
    ("хттп", "HTTP"),
    ("хттпс", "HTTPS"),
    ("скл", "SQL"),
    ("эскюэль", "SQL"),
    ("пнг", "PNG"),
    ("джипег", "JPEG"),
    ("мвп", "MVP"),
    ("кпи", "KPI"),
    ("сео", "SEO"),
    ("смм", "SMM"),
    ("црм", "CRM"),
    ("саас", "SaaS"),
    ("ридми", "README"),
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
    ("джсон", "JSON"),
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
    ("гитигнор", ".gitignore"),
    ("дотенв", ".env"),
    ("опенсорс", "open source"),
    ("вайбкодинг", "vibe coding"),
];

/// Bare English loanwords commonly spoken verbatim inside Russian/Ukrainian sentences.
/// Only words people really write in Latin script belong here: no everyday Russian words
/// ("дедлайн", "плагин", "хайп") and no homographs ("стендап" the comedy, "редис" the vegetable).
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
    // Engineering & UI terms
    ("бэкенд", "backend"),
    ("бекенд", "backend"),
    ("фронтенд", "frontend"),
    ("фулстек", "fullstack"),
    ("фуллстек", "fullstack"),
    ("фулстэк", "fullstack"),
    ("фуллстэк", "fullstack"),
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
    ("лейтенси", "latency"),
    ("латенси", "latency"),
    ("пайплайн", "pipeline"),
    ("воркфлоу", "workflow"),
    ("роудмап", "roadmap"),
    ("роадмап", "roadmap"),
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
    ("маркдаун", "markdown"),
    ("регекс", "regex"),
    ("реджекс", "regex"),
    ("чейнджлог", "changelog"),
    ("ченджлог", "changelog"),
    ("кодбейс", "codebase"),
    ("стейджинг", "staging"),
    ("овервью", "overview"),
    ("бэклог", "backlog"),
    ("беклог", "backlog"),
    ("ишью", "issue"),
    ("тоггл", "toggle"),
    ("тогл", "toggle"),
    ("ховер", "hover"),
    ("рантайм", "runtime"),
    ("фетч", "fetch"),
    ("форк", "fork"),
    ("анфорчунатли", "unfortunately"),
    ("хоунестли", "honestly"),
    ("онестли", "honestly"),
    ("дефинитли", "definitely"),
    ("эбсолютли", "absolutely"),
    ("эгзактли", "exactly"),
    ("ггвп", "GGWP"),
    ("идк", "IDK"),
    ("фомо", "FOMO"),
    ("анстейбл", "unstable"),
    ("стейбл", "stable"),
    ("анду", "undo"),
    ("реду", "redo"),
    ("монорепо", "monorepo"),
    ("бойлерплейт", "boilerplate"),
    ("неймспейс", "namespace"),
    ("энвайронмент", "environment"),
    ("депенденси", "dependency"),
    ("дебаунс", "debounce"),
    ("стейтменеджмент", "state management"),
    ("инференс", "inference"),
    ("эмбеддинг", "embedding"),
    ("файнтюнинг", "fine-tuning"),
    ("бэктрейс", "backtrace"),
    ("стектрейс", "stack trace"),
    ("стэктрейс", "stack trace"),
    ("сайдбар", "sidebar"),
    ("навбар", "navbar"),
    ("тулбар", "toolbar"),
    ("тулкит", "toolkit"),
    ("флексбокс", "flexbox"),
    ("брейкпоинт", "breakpoint"),
    ("вьюпорт", "viewport"),
    ("плейсхолдер", "placeholder"),
    ("драйран", "dry run"),
    ("код-ревью", "code review"),
    ("пул-реквест", "pull request"),
    ("пулл-реквест", "pull request"),
    ("мердж-реквест", "merge request"),
    ("опен-сорс", "open source"),
    ("фронт-енд", "frontend"),
    ("фронт-энд", "frontend"),
    ("бэк-енд", "backend"),
    ("бэк-энд", "backend"),
    ("фулл-стек", "full stack"),
    ("фул-стек", "full stack"),
    ("воркспейс", "workspace"),
    ("репо", "repo"),
    ("пулреквест", "pull request"),
];

/// People the recognizer sometimes writes in Latin script: (Latin, Russian, Ukrainian).
const NAME_MAP: &[(&str, &str, &str)] = &[
    ("trump", "Трамп", "Трамп"),
    ("donald", "Дональд", "Дональд"),
    ("biden", "Байден", "Байден"),
    ("obama", "Обама", "Обама"),
    ("clinton", "Клинтон", "Клінтон"),
    ("vance", "Вэнс", "Венс"),
    ("musk", "Маск", "Маск"),
    ("elon", "Илон", "Ілон"),
    ("zuckerberg", "Цукерберг", "Цукерберг"),
    ("bezos", "Безос", "Безос"),
    ("altman", "Альтман", "Альтман"),
    ("putin", "Путин", "Путін"),
    ("zelensky", "Зеленский", "Зеленський"),
    ("zelenskyy", "Зеленский", "Зеленський"),
    ("macron", "Макрон", "Макрон"),
    ("merz", "Мерц", "Мерц"),
    ("netanyahu", "Нетаньяху", "Нетаньягу"),
    ("epstein", "Эпштейн", "Епштейн"),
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

/// "Trump" -> "Трамп", "Trump'а" -> "Трампа". `None` for anything that is not a known name.
fn cyrillic_name(core: &str, language: &str) -> Option<String> {
    let end = core.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(core.len());
    let (latin, rest) = core.split_at(end);
    let &(_, ru, uk) = NAME_MAP.iter().find(|(k, _, _)| latin.eq_ignore_ascii_case(k))?;
    let name = if language == "uk" { uk } else { ru };
    let ending = rest.trim_start_matches(['\'', '’', '-']);
    let is_ending = !ending.is_empty()
        && ending.chars().count() <= 3
        && ending.chars().all(|c| matches!(c, 'а'..='я' | 'і' | 'ї' | 'є'))
        && !name.ends_with(['а', 'у', 'й']);
    (rest.is_empty() || is_ending).then(|| format!("{name}{ending}"))
}

/// Whether a Latin word next to a name means the name belongs to an English phrase ("Trump Tower").
/// Another name or a brand does not.
fn is_english_word(core: &str, language: &str) -> bool {
    core.starts_with(|c: char| c.is_ascii_alphabetic())
        && cyrillic_name(core, language).is_none()
        && !PROPER_WORD_MAP.iter().any(|(_, brand)| *brand == core)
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
        // 0. People's names stay Cyrillic unless they are part of an English phrase.
        if let Some(name) = cyrillic_name(parsed[i].1, language) {
            let after_english = i > 0
                && parsed[i - 1].2.is_empty()
                && parsed[i].0.is_empty()
                && is_english_word(parsed[i - 1].1, language);
            let before_english = parsed.get(i + 1).is_some_and(|next| {
                parsed[i].2.is_empty() && next.0.is_empty() && is_english_word(next.1, language)
            });
            if !after_english && !before_english {
                out_tokens.push(format!("{}{name}{}", parsed[i].0, parsed[i].2));
                i += 1;
                continue;
            }
        }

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
            restore_english("Детейлс потом, а оверлей в фигма!", "ru"),
            "Details потом, а overlay в Figma!"
        );
    }

    #[test]
    fn names_stay_cyrillic() {
        let input = "Вчера Трамп и Маск говорили про ИИ.";
        assert_eq!(restore_english(input, "ru"), input);
        assert_eq!(
            restore_english("Donald Trump, Elon Musk и пост Trump'а в Twitter Trump удалил.", "ru"),
            "Дональд Трамп, Илон Маск и пост Трампа в Twitter Трамп удалил."
        );
        assert_eq!(restore_english("Це сказав Putin.", "uk"), "Це сказав Путін.");
        let english = "Стоим у Trump Tower, это Trump's идея.";
        assert_eq!(restore_english(english, "ru"), english);
    }

    #[test]
    fn everyday_words_are_not_translated() {
        let input = "Купил редис, потянул мускул, сходил на стендап. Респект, дедлайн завтра, \
                     плагин и апдейт готовы. Мой друг Джейсон любит Клод Моне.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn restores_spelled_out_acronyms_and_new_brands() {
        assert_eq!(
            restore_english("Эй ай от опен эй ай, клод код, эм си пи и фотошоп.", "ru"),
            "AI от OpenAI, Claude Code, MCP и Photoshop."
        );
    }

    #[test]
    fn restores_the_wider_vocabulary() {
        assert_eq!(
            restore_english(
                "Настрой гитхаб экшнс, прогони код-ревью и глянь мемори лик в реакт нейтив.",
                "ru"
            ),
            "Настрой GitHub Actions, прогони code review и глянь memory leak в React Native."
        );
        let input = "Куда ехать на сафари? Гигабайт памяти, ремикс и призма. Кринж, сорри.";
        assert_eq!(restore_english(input, "ru"), input);
    }

    #[test]
    fn phrases_are_listed_once() {
        let mut seen = std::collections::HashSet::new();
        for (words, _, _) in PHRASE_MAP {
            assert!(seen.insert(words), "{words:?} is listed twice");
        }
    }

    #[test]
    fn single_words_are_listed_once() {
        let mut seen = std::collections::HashSet::new();
        for (word, _) in PROPER_WORD_MAP.iter().chain(COMMON_WORD_MAP) {
            assert!(seen.insert(word), "{word} is listed twice");
        }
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
