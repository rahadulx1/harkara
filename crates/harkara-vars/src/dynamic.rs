//! Postman's dynamic variables, such as `{{$guid}}`.
//!
//! The names and value shapes follow Postman's documented list; the word lists are our own.

use jiff::{SignedDuration, Timestamp, Zoned};
use rand::{rngs::ThreadRng, RngExt};

const FIRST: &[&str] = &[
    "Amina", "Carlos", "Dalia", "Elena", "Farid", "Grace", "Hiro", "Ines", "Jonas", "Kavya",
    "Liam", "Mei", "Nadia", "Omar", "Priya", "Rafi", "Sofia", "Tariq", "Uma", "Yusuf",
];
const LAST: &[&str] = &[
    "Ahmed",
    "Bauer",
    "Chowdhury",
    "Diaz",
    "Eriksen",
    "Fischer",
    "Garcia",
    "Haque",
    "Ito",
    "Jensen",
    "Khan",
    "Lopez",
    "Miller",
    "Novak",
    "Okafor",
    "Patel",
    "Rahman",
    "Silva",
    "Tanaka",
    "Weber",
];
const CITY: &[&str] = &[
    "Dhaka", "Lisbon", "Osaka", "Toronto", "Nairobi", "Oslo", "Lima", "Austin", "Leeds", "Pune",
];
const COUNTRY: &[(&str, &str)] = &[
    ("Bangladesh", "BD"),
    ("Portugal", "PT"),
    ("Japan", "JP"),
    ("Canada", "CA"),
    ("Kenya", "KE"),
    ("Norway", "NO"),
    ("Peru", "PE"),
    ("Germany", "DE"),
];
const STREET: &[&str] = &["Street", "Avenue", "Road", "Lane", "Drive", "Court", "Way"];
const COLOR: &[&str] = &[
    "red", "green", "blue", "yellow", "purple", "teal", "orange", "indigo", "silver", "black",
];
const DEPARTMENT: &[&str] = &[
    "Books",
    "Garden",
    "Electronics",
    "Toys",
    "Grocery",
    "Shoes",
    "Music",
    "Health",
];
const PRODUCT_ADJ: &[&str] = &[
    "Handmade",
    "Refined",
    "Practical",
    "Sleek",
    "Rustic",
    "Compact",
    "Durable",
];
const MATERIAL: &[&str] = &[
    "Steel", "Wooden", "Cotton", "Granite", "Rubber", "Plastic", "Bamboo",
];
const PRODUCT: &[&str] = &[
    "Chair", "Lamp", "Keyboard", "Table", "Shirt", "Bike", "Bottle", "Clock",
];
const COMPANY_SUFFIX: &[&str] = &["Inc", "LLC", "Group", "and Sons"];
const CATCH_ADJ: &[&str] = &[
    "Adaptive",
    "Balanced",
    "Configurable",
    "Distributed",
    "Ergonomic",
    "Integrated",
    "Streamlined",
];
const CATCH_DESC: &[&str] = &[
    "asynchronous",
    "bifurcated",
    "context-sensitive",
    "modular",
    "real-time",
    "scalable",
    "static",
];
const CATCH_NOUN: &[&str] = &[
    "adapter",
    "analyzer",
    "framework",
    "protocol",
    "toolset",
    "workforce",
    "interface",
];
const BS_BUZZ: &[&str] = &[
    "deliver",
    "embrace",
    "enable",
    "optimize",
    "scale",
    "streamline",
    "transform",
];
const BS_ADJ: &[&str] = &[
    "cross-platform",
    "enterprise",
    "frictionless",
    "global",
    "open-source",
    "scalable",
];
const BS_NOUN: &[&str] = &[
    "channels",
    "communities",
    "markets",
    "networks",
    "platforms",
    "systems",
];
const DB_COLUMN: &[&str] = &[
    "id",
    "name",
    "email",
    "status",
    "createdAt",
    "updatedAt",
    "token",
    "category",
];
const DB_TYPE: &[&str] = &[
    "int",
    "varchar",
    "text",
    "date",
    "boolean",
    "decimal",
    "timestamp",
];
const DB_COLLATION: &[&str] = &[
    "utf8_unicode_ci",
    "utf8_general_ci",
    "utf8_bin",
    "ascii_bin",
];
const DB_ENGINE: &[&str] = &["InnoDB", "MyISAM", "MEMORY", "ARCHIVE"];
const MONTH: &[&str] = &[
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAY: &[&str] = &[
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
const ACCOUNT: &[&str] = &[
    "Checking",
    "Savings",
    "Investment",
    "Home Loan",
    "Credit Card",
    "Auto Loan",
];
const TRANSACTION: &[&str] = &["deposit", "withdrawal", "payment", "invoice"];
const CURRENCY: &[(&str, &str, &str)] = &[
    ("BDT", "Taka", "৳"),
    ("USD", "US Dollar", "$"),
    ("EUR", "Euro", "€"),
    ("GBP", "Pound Sterling", "£"),
    ("JPY", "Yen", "¥"),
];
const ABBREVIATION: &[&str] = &[
    "API", "CSS", "HTTP", "JSON", "RAM", "SQL", "SSD", "TCP", "XML",
];
const HACKER_ADJ: &[&str] = &[
    "auxiliary",
    "digital",
    "haptic",
    "mobile",
    "neural",
    "optical",
    "virtual",
    "wireless",
];
const HACKER_NOUN: &[&str] = &[
    "array",
    "bandwidth",
    "capacitor",
    "firewall",
    "monitor",
    "panel",
    "port",
    "sensor",
];
const HACKER_VERB: &[(&str, &str)] = &[
    ("back up", "backing up"),
    ("bypass", "bypassing"),
    ("compress", "compressing"),
    ("index", "indexing"),
    ("parse", "parsing"),
    ("reboot", "rebooting"),
];
const LOREM: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipisci",
    "velit",
    "sed",
    "quia",
    "non",
    "numquam",
    "eius",
    "modi",
    "tempora",
    "magnam",
    "aliquam",
    "quaerat",
    "fugit",
    "nihil",
];
const WORD: &[&str] = &[
    "array",
    "bridge",
    "circuit",
    "Garden",
    "matrix",
    "payment",
    "Program",
    "Specialist",
    "system",
    "Table",
    "transmit",
    "withdrawal",
];
const TLD: &[&str] = &["com", "net", "org", "info", "biz", "name"];
const JOB_DESC: &[&str] = &[
    "Lead",
    "Senior",
    "District",
    "Regional",
    "Global",
    "Internal",
    "Principal",
];
const JOB_AREA: &[&str] = &[
    "Accounts",
    "Brand",
    "Creative",
    "Data",
    "Identity",
    "Marketing",
    "Operations",
    "Security",
];
const JOB_TYPE: &[&str] = &[
    "Analyst",
    "Architect",
    "Consultant",
    "Coordinator",
    "Engineer",
    "Executive",
    "Manager",
];
const COMMON_FILE: &[(&str, &str)] = &[
    ("pdf", "application/pdf"),
    ("mp3", "audio/mpeg"),
    ("png", "image/png"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("html", "text/html"),
    ("mp4", "video/mp4"),
];
const DIRECTORY: &[&str] = &[
    "/usr/share",
    "/var/log",
    "/opt/bin",
    "/home/user",
    "/etc/defaults",
    "/tmp",
];
const LOCALE: &[&str] = &["en", "bn", "de", "es", "fr", "ja", "pt", "ar", "hi"];
const AGENT: &[&str] = &[
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Safari/605.1.15",
    "Mozilla/5.0 (X11; Linux x86_64; rv:120.0) Gecko/20100101 Firefox/120.0",
];
const IMAGES: &[&str] = &[
    "Abstract",
    "Animals",
    "Business",
    "Cats",
    "City",
    "Food",
    "Nightlife",
    "Fashion",
    "People",
    "Nature",
    "Sports",
    "Transport",
];
const DIGITS: &str = "0123456789";
const HEX: &str = "0123456789abcdef";
const UPPER: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ";
const LOWER_NUM: &str = "abcdefghijklmnopqrstuvwxyz0123456789";
const MIXED: &str = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz123456789";

struct Gen(ThreadRng);

impl Gen {
    fn int(&mut self, low: u32, high: u32) -> u32 {
        self.0.random_range(low..=high)
    }

    fn pick<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.0.random_range(0..list.len())]
    }

    fn chars(&mut self, alphabet: &str, n: usize) -> String {
        (0..n)
            .map(|_| self.pick(alphabet.as_bytes()) as char)
            .collect()
    }

    fn many(&mut self, n: u32, separator: &str, mut f: impl FnMut(&mut Self) -> String) -> String {
        (0..n).map(|_| f(self)).collect::<Vec<_>>().join(separator)
    }

    fn sentence(&mut self) -> String {
        let n = self.int(3, 10);
        let s = self.many(n, " ", |g| g.pick(LOREM).into());
        format!("{}{}.", s[..1].to_uppercase(), &s[1..])
    }

    fn sentences(&mut self, low: u32, high: u32, separator: &str) -> String {
        let n = self.int(low, high);
        self.many(n, separator, Self::sentence)
    }

    fn user(&mut self) -> String {
        format!(
            "{}_{}{}",
            self.pick(FIRST),
            self.pick(LAST),
            self.int(1, 99)
        )
    }

    fn domain_word(&mut self) -> String {
        self.pick(FIRST).to_lowercase()
    }

    fn domain(&mut self) -> String {
        format!("{}.{}", self.domain_word(), self.pick(TLD))
    }

    fn slug(&mut self) -> String {
        format!(
            "{}_{}",
            self.pick(WORD).to_lowercase(),
            self.pick(WORD).to_lowercase()
        )
    }

    fn date(&mut self, low_minutes: i64, high_minutes: i64) -> String {
        let t = Zoned::now()
            + SignedDuration::from_mins(self.0.random_range(low_minutes..=high_minutes));
        t.strftime("%a %b %d %Y %H:%M:%S GMT%z").to_string()
    }

    fn name(&mut self) -> String {
        format!("{} {}", self.pick(FIRST), self.pick(LAST))
    }
}

/// Returns a new value for `$name`, or `None` when it is not a dynamic variable.
pub fn generate(name: &str) -> Option<String> {
    let name = name.strip_prefix('$')?;
    let g = &mut Gen(rand::rng());
    const YEAR: i64 = 365 * 24 * 60;
    if let Some(topic) = name
        .strip_prefix("random")
        .and_then(|n| n.strip_suffix("Image"))
    {
        if IMAGES.contains(&topic) {
            return Some(format!(
                "http://placeimg.com/640/480/{}",
                topic.to_lowercase()
            ));
        }
    }
    Some(match name {
        "guid" | "randomUUID" => uuid::Uuid::new_v4().to_string(),
        "timestamp" => Timestamp::now().as_second().to_string(),
        "isoTimestamp" => format!("{:.3}", Timestamp::now()),
        "randomInt" => g.int(0, 1000).to_string(),
        "randomPhoneNumber" => format!("{}-{}-{}", g.int(200, 999), g.int(200, 999), g.chars(DIGITS, 4)),
        "randomPhoneNumberExt" => {
            format!("{}-{}-{}-{}", g.int(10, 99), g.int(200, 999), g.int(200, 999), g.chars(DIGITS, 4))
        }
        "randomLocale" => g.pick(LOCALE).into(),
        "randomWords" => {
            let n = g.int(2, 4);
            g.many(n, " ", |g| g.pick(WORD).into())
        }
        "randomFilePath" => format!("{}/{}.{}", g.pick(DIRECTORY), g.slug(), g.pick(COMMON_FILE).0),
        "randomDirectoryPath" => g.pick(DIRECTORY).into(),
        "randomCity" => g.pick(CITY).into(),
        "randomStreetName" => format!("{} {}", g.pick(LAST), g.pick(STREET)),
        "randomStreetAddress" => format!("{} {} {}", g.int(1, 9999), g.pick(LAST), g.pick(STREET)),
        "randomCountry" => g.pick(COUNTRY).0.into(),
        "randomCountryCode" => g.pick(COUNTRY).1.into(),
        "randomLatitude" => format!("{:.4}", g.0.random_range(-90.0..90.0)),
        "randomLongitude" => format!("{:.4}", g.0.random_range(-180.0..180.0)),
        "randomColor" => g.pick(COLOR).into(),
        "randomDepartment" => g.pick(DEPARTMENT).into(),
        "randomProductName" => format!("{} {} {}", g.pick(PRODUCT_ADJ), g.pick(MATERIAL), g.pick(PRODUCT)),
        "randomProductAdjective" => g.pick(PRODUCT_ADJ).into(),
        "randomProductMaterial" => g.pick(MATERIAL).into(),
        "randomProduct" => g.pick(PRODUCT).into(),
        "randomCompanyName" => format!("{} {}", g.pick(LAST), g.pick(COMPANY_SUFFIX)),
        "randomCompanySuffix" => g.pick(COMPANY_SUFFIX).into(),
        "randomCatchPhrase" => format!("{} {} {}", g.pick(CATCH_ADJ), g.pick(CATCH_DESC), g.pick(CATCH_NOUN)),
        "randomBs" => format!("{} {} {}", g.pick(BS_BUZZ), g.pick(BS_ADJ), g.pick(BS_NOUN)),
        "randomCatchPhraseAdjective" => g.pick(CATCH_ADJ).into(),
        "randomCatchPhraseDescriptor" => g.pick(CATCH_DESC).into(),
        "randomCatchPhraseNoun" => g.pick(CATCH_NOUN).into(),
        "randomBsAdjective" => g.pick(BS_ADJ).into(),
        "randomBsBuzz" => g.pick(BS_BUZZ).into(),
        "randomBsNoun" => g.pick(BS_NOUN).into(),
        "randomDatabaseColumn" => g.pick(DB_COLUMN).into(),
        "randomDatabaseType" => g.pick(DB_TYPE).into(),
        "randomDatabaseCollation" => g.pick(DB_COLLATION).into(),
        "randomDatabaseEngine" => g.pick(DB_ENGINE).into(),
        "randomDatePast" => g.date(-YEAR, -1),
        "randomDateFuture" => g.date(1, YEAR),
        "randomDateRecent" => g.date(-24 * 60, -1),
        "randomMonth" => g.pick(MONTH).into(),
        "randomWeekday" => g.pick(WEEKDAY).into(),
        "randomBankAccount" => g.chars(DIGITS, 8),
        "randomBankAccountName" => format!("{} Account", g.pick(ACCOUNT)),
        "randomCreditCardMask" => g.chars(DIGITS, 4),
        "randomPrice" => format!("{:.2}", g.0.random_range(0.0..1000.0)),
        "randomTransactionType" => g.pick(TRANSACTION).into(),
        "randomCurrencyCode" => g.pick(CURRENCY).0.into(),
        "randomCurrencyName" => g.pick(CURRENCY).1.into(),
        "randomCurrencySymbol" => g.pick(CURRENCY).2.into(),
        "randomBitcoin" => format!("3{}", g.chars(MIXED, 32)),
        "randomBankAccountIban" => format!("DE{}", g.chars(DIGITS, 20)),
        "randomBankAccountBic" => format!("{}{}{}", g.chars(UPPER, 4), g.pick(COUNTRY).1, g.chars(UPPER, 2)),
        "randomAbbreviation" => g.pick(ABBREVIATION).into(),
        "randomAdjective" => g.pick(HACKER_ADJ).into(),
        "randomNoun" => g.pick(HACKER_NOUN).into(),
        "randomVerb" => g.pick(HACKER_VERB).0.into(),
        "randomIngverb" => g.pick(HACKER_VERB).1.into(),
        "randomPhrase" => format!(
            "Try to {} the {} {}, maybe it will {} the {} {}!",
            g.pick(HACKER_VERB).0,
            g.pick(ABBREVIATION),
            g.pick(HACKER_NOUN),
            g.pick(HACKER_VERB).0,
            g.pick(HACKER_ADJ),
            g.pick(HACKER_NOUN)
        ),
        "randomAvatarImage" => format!("https://cdn.fakercloud.com/avatars/{}_128.jpg", g.domain_word()),
        "randomImageUrl" => "http://placeimg.com/640/480".into(),
        "randomImageDataUri" => "data:image/svg+xml;charset=UTF-8,%3Csvg%20xmlns%3D%22http%3A%2F%2Fwww.w3.org%2F2000%2Fsvg%22%20width%3D%22640%22%20height%3D%22480%22%2F%3E".into(),
        "randomEmail" => format!("{}@{}", g.user(), g.pick(&["gmail.com", "yahoo.com", "hotmail.com"])),
        "randomExampleEmail" => format!("{}@example.{}", g.user(), g.pick(&["com", "net", "org"])),
        "randomUserName" => g.user(),
        "randomProtocol" => g.pick(&["http", "https"]).into(),
        "randomUrl" => format!("{}://{}", g.pick(&["http", "https"]), g.domain()),
        "randomDomainName" => g.domain(),
        "randomDomainSuffix" => g.pick(TLD).into(),
        "randomDomainWord" => g.domain_word(),
        "randomIP" => g.many(4, ".", |g| g.int(0, 255).to_string()),
        "randomIPV6" => g.many(8, ":", |g| g.chars(HEX, 4)),
        "randomUserAgent" => g.pick(AGENT).into(),
        "randomHexColor" => format!("#{}", g.chars(HEX, 6)),
        "randomMACAddress" => g.many(6, ":", |g| g.chars(HEX, 2)),
        "randomPassword" => g.chars(MIXED, 15),
        "randomLoremWord" => g.pick(LOREM).into(),
        "randomLoremWords" => g.many(3, " ", |g| g.pick(LOREM).into()),
        "randomLoremSlug" => g.many(3, "-", |g| g.pick(LOREM).into()),
        "randomLoremSentence" => g.sentence(),
        "randomLoremSentences" => g.sentences(2, 6, " "),
        "randomLoremParagraph" | "randomLoremText" => g.sentences(3, 6, " "),
        "randomLoremParagraphs" => g.many(3, "\n \r", |g| g.sentences(3, 6, " ")),
        "randomLoremLines" => g.sentences(1, 5, "\n"),
        "randomFirstName" => g.pick(FIRST).into(),
        "randomLastName" => g.pick(LAST).into(),
        "randomFullName" => g.name(),
        "randomJobTitle" => format!("{} {} {}", g.pick(JOB_DESC), g.pick(JOB_AREA), g.pick(JOB_TYPE)),
        "randomNamePrefix" => g.pick(&["Mr.", "Mrs.", "Ms.", "Miss", "Dr."]).into(),
        "randomNameSuffix" => g.pick(&["Jr.", "Sr.", "I", "II", "III", "MD", "PhD"]).into(),
        "randomJobDescriptor" => g.pick(JOB_DESC).into(),
        "randomJobArea" => g.pick(JOB_AREA).into(),
        "randomJobType" => g.pick(JOB_TYPE).into(),
        "randomBoolean" => g.0.random::<bool>().to_string(),
        "randomWord" => g.pick(WORD).into(),
        "randomAlphaNumeric" => g.chars(LOWER_NUM, 1),
        "randomFileName" | "randomCommonFileName" => format!("{}.{}", g.slug(), g.pick(COMMON_FILE).0),
        "randomMimeType" => g.pick(COMMON_FILE).1.into(),
        "randomCommonFileType" | "randomFileType" => {
            g.pick(COMMON_FILE).1.split('/').next().unwrap_or_default().into()
        }
        "randomCommonFileExt" | "randomFileExt" => g.pick(COMMON_FILE).0.into(),
        "randomSemver" => format!("{}.{}.{}", g.int(0, 9), g.int(0, 9), g.int(0, 9)),
        _ => return None,
    })
}
