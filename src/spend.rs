//! Whether a yes to a question spends money: buying, booking, ordering,
//! upgrading a plan, subscribing, renewing, paying, or an answer with a price
//! (English and German). Always the user's (`questions::must_escalate`), and
//! no yes of the tower's own (a PR, a dev deploy, a standing answer) covers it.
//!
//! Read clause by clause, from what is asked and what its options say: never
//! from the session's task, nor a shell command. A shop's own words ("the buy
//! button", "sort order", "the booking page") and what something has cost
//! already ("the run cost 2 dollars, shall I commit?") spend nothing. In doubt
//! it does: a card too many costs a look.

use crate::questions::QuestionSet;

/// A yes to `set` spends money, by its question, its options, the replies
/// recommended for it, and the message's own words around the question.
pub fn asked(set: &QuestionSet) -> bool {
    let mut parts: Vec<String> = vec![set.title.clone()];
    for t in &set.tabs {
        parts.push(t.question.clone());
        parts.extend(t.options.iter().flat_map(|o| [o.label.clone(), o.description.clone()]));
    }
    match set.kind.as_str() {
        "text" => {
            for o in set.recommendations.iter().flatten().flat_map(|r| r.options.iter()) {
                parts.push(o.label.clone());
                parts.extend(o.choice.as_str().or_else(|| o.choice["other"].as_str()).map(String::from));
            }
            parts.extend(crate::questions::asked_parts(&set.detail, true));
        }
        "claude-ask" => {}
        // A plan is read as a plan, and a command by what it does (`questions::reason_of`).
        "claude-plan" => return false,
        _ if crate::questions::shell_command(set).is_some() => return false,
        _ => {}
    }
    // The answer "Upgrade", where a quota is used up: of a library it says which.
    let bare = parts.iter().any(|p| matches!(p.trim().to_lowercase().as_str(), "upgrade" | "upgrade now" | "upgraden" | "extend" | "verlängern"));
    let of = ["plan", "tier", "quota", "limit", "account", "subscription", "credits", "licence", "license", "domain", "kontingent", "tarif", "abo", "konto", "lizenz"];
    let words: Vec<String> = clauses(&[&parts.join("\n"), set.detail.as_str()].join("\n")).concat();
    parts.iter().any(|p| spends(p)) || (bare && words.iter().any(|w| of.contains(&w.as_str())))
}

/// Doing what `text` says, or saying yes to it, spends money.
pub fn spends(text: &str) -> bool {
    let all = clauses(text);
    let (mut paid_already, mut shown) = (false, false);
    let one = all.iter().any(|c| {
        let ws: Vec<&str> = c.iter().map(String::as_str).collect();
        // ("I spent forty minutes and 1.80 USD", "the usage was high, about $6": the same report goes on.)
        paid_already = reported(&ws) || (paid_already && matches!(ws[0], "and" | "und" | "about" | "around" | "roughly" | "mostly" | "rund" | "etwa" | "circa" | "ca"));
        // ("Should it show as 40 € or as €40?")
        shown = works(&ws) || (shown && matches!(ws[0], "or" | "oder" | "and" | "und"));
        let works = shown;
        buys(&ws, all.len() == 1) || plan(&ws) || (!works && charged(&ws)) || (price(&ws, works) && !paid_already)
    });
    // "The free tier has no custom domain. Upgrading fixes that."
    let any = |of: &[&str]| all.iter().flatten().any(|w| of.contains(&w.as_str()));
    let free = all.iter().any(|c| c.windows(2).any(|p| matches!(p[0].as_str(), "free" | "kostenlose" | "kostenlosen" | "kostenloser") && matches!(p[1].as_str(), "tier" | "plan" | "account" | "tarif" | "konto" | "speicher")));
    one || (free && any(&["upgrade", "upgrading", "upgraden", "wechseln", "erweitern", "hochstufen"]))
}

/// The clauses of `text`, each as its bare words in lower case: what a comma,
/// a colon or an "and" joins is two of them, a decimal comma is none.
fn clauses(text: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = vec![vec![]];
    for line in text.lines() {
        let mut words = line.split_whitespace().peekable();
        while let Some(raw) = words.next() {
            let bare = raw.to_lowercase();
            let w = bare.trim_matches(|c: char| !(c.is_alphanumeric() || "€$£".contains(c))).replace(['’', '\''], "");
            let far = w == "so" && words.peek().is_some_and(|n| n.starts_with("far"));
            if !far && matches!(w.as_str(), "and" | "but" | "or" | "und" | "aber" | "oder" | "so" | "then") {
                out.push(vec![w]);
                continue;
            }
            if w.is_empty() {
                // ("–", "->": what stands after it is said apart.)
                out.push(vec![]);
                continue;
            }
            // A path, a link or a name in code says nothing of money.
            if !(bare.contains("://") || w.matches('/').count() > 1 || w.contains('_') || w.contains("::")) {
                out.last_mut().unwrap().push(w);
            }
            if raw.ends_with([',', ';', ':', '.', '!', '?', ')']) {
                out.push(vec![]);
            }
        }
        out.push(vec![]);
    }
    out.retain(|c| !c.is_empty());
    out
}

/// What a shop's software is made of: "the buy button", "the order form".
const PARTS: &[&str] = &[
    "button", "buttons", "page", "pages", "form", "forms", "flow", "flows", "link", "links", "endpoint", "endpoints", "api", "table", "tables", "status", "number", "numbers", "list", "lists", "screen",
    "screens", "route", "routes", "test", "tests", "field", "fields", "column", "columns", "history", "view", "views", "component", "event", "events", "handler", "handlers", "service", "confirmation",
    "process", "step", "steps", "label", "labels", "text", "texts", "dialog", "module", "model", "record", "records", "data", "id", "ids", "email", "emails", "mail", "mails", "widget", "calendar",
    "by", "of", "matters", "logic", "code", "function", "queue", "hook", "webhook", "stream", "streams", "schema", "type", "types", "states", "state", "icon", "tab", "menu", "overview", "summary",
    "mode", "tile", "tiles", "toggle", "switch", "option", "options", "badge", "banner", "filter", "price", "prices", "count", "total", "totals", "system", "app", "schnittstelle", "seite", "formular", "knopf", "maske",
];

/// The one word that says a yes buys something, used as what is done.
/// `alone`: nothing else is said ("Order" as an answer, not over a list).
fn buys(ws: &[&str], alone: bool) -> bool {
    let next = |i: usize| ws.get(i + 1).copied().unwrap_or("");
    let before = |i: usize| i.checked_sub(1).map_or("", |k| ws[k]);
    // ("I can book it now if you say so.")
    let offers = |i: usize| i > 1 && matches!(ws[i - 1], "can" | "could" | "will" | "would") && matches!(ws[i - 2], "i" | "we");
    // (At the start of an option, or after "I", "to", "we", "or …": something done, not "the order".)
    let done = |i: usize| {
        !PARTS.contains(&next(i))
            && (alone || ws[i] != "order" || ws.len() > 1)
            && !ws[..i].iter().any(|w| matches!(*w, "customers" | "guests" | "visitors" | "people" | "users" | "readers"))
            && (offers(i) || matches!(before(i), "" | "i" | "we" | "to" | "and" | "or" | "so" | "then" | "just" | "now" | "also" | "please" | "me" | "must" | "should" | "not" | "first" | "you" | "already" | "simply" | "directly"))
    };
    // ("Rename the class to Order": a word in the code.)
    if ws.iter().any(|w| matches!(*w, "rename" | "renamed" | "renaming" | "refactor" | "class" | "umbenennen")) {
        return false;
    }
    let has = |of: &[&str]| ws.iter().any(|w| of.contains(w));
    // "Place the order?", "Soll ich die Bestellung abschicken?"
    if has(&["place", "submit", "send", "confirm", "abschicken", "abschicke", "aufgeben", "absenden", "auslösen", "schalten", "schalte", "run"])
        && ws.iter().enumerate().any(|(i, w)| matches!(*w, "order" | "bestellung" | "buchung" | "ad" | "advert" | "anzeige" | "inserat") && !PARTS.contains(&next(i)) && !(*w == "order" && before(i) == "in"))
        && !(has(&["run", "send", "confirm"]) && has(&["order"]) && !ws.windows(2).any(|p| matches!(p[0], "the" | "an" | "this" | "purchase") && p[1] == "order"))
    {
        return true;
    }
    if ws.windows(3).any(|p| p[0].starts_with("sign") && (p[1] == "up" || p[2] == "up")) && has(&["for"]) {
        return true;
    }
    let sorted = ws.iter().any(|w| ["sort", "sorted", "sorting", "alphabetically", "ascending", "descending"].contains(w)) || ws.windows(2).any(|p| p[0] == "by" && ["name", "date", "price", "size", "number", "time", "id"].contains(&p[1]));
    ws.iter().enumerate().any(|(i, w)| match *w {
        "buy" | "purchase" | "pay" | "book" | "prepay" | "repurchase" | "reorder" | "rent" | "hire" | "lease" | "reserve" | "restock" => done(i) && !(*w == "pay" && next(i) == "attention"),
        "order" => done(i) && !sorted,
        "buying" | "purchasing" | "paying" | "booking" | "ordering" => {
            matches!(next(i), "a" | "an" | "the" | "it" | "them" | "more" | "another" | "one" | "two" | "three" | "extra" | "additional" | "for" | "new") || next(i).starts_with(|c: char| c.is_ascii_digit())
        }
        "renew" => done(i) && !has(&["certificate", "certificates", "token", "tokens", "session", "lock", "cache"]),
        "überweisen" | "überweise" | "mieten" | "miete" | "anmieten" | "reservieren" | "reserviere" | "kaufen" | "kaufe" | "nachkaufen" | "zukaufen" | "bestellen" | "bestelle" | "nachbestellen" | "buchen" | "buche" | "dazubuchen" | "erwerben" | "erwerbe" | "dazubuche" | "abonnieren" | "abonniere" | "bezahlen" | "bezahle" => {
            // ("Können Gäste hier Boote buchen?": what the shop's guests do.)
            !matches!(before(i), "beim" | "das" | "des" | "zum" | "vom") && !ws.iter().any(|w| matches!(*w, "kunden" | "gäste" | "nutzer" | "besucher" | "kunde" | "gast"))
        }
        "subscribe" | "subscribing" => {
            !ws[i..].iter().any(|w| {
                matches!(*w, "event" | "events" | "stream" | "streams" | "store" | "channel" | "channels" | "topic" | "topics" | "newsletter" | "change" | "changes" | "state" | "update" | "updates" | "webhook" | "socket" | "queue" | "signal" | "feed" | "button" | "page" | "form" | "component" | "hook" | "link" | "users")
            })
        }
        _ => false,
    })
}

/// A plan, a tier, seats or credits that cost more: taking, upgrading or renewing one.
fn plan(ws: &[&str]) -> bool {
    let has = |of: &[&str]| ws.iter().any(|w| of.contains(w));
    // (German puts them in one word: "Jahresabo".)
    let german = ws.iter().any(|w| w.len() > 4 && (w.ends_with("vertrag") || w.ends_with("abo") || w.ends_with("abonnement") || w.ends_with("tarif")));
    let thing = german || has(&[
        "wartung", "jahr",
        "plan", "tier", "subscription", "account", "seat", "seats", "licence", "licences", "license", "licenses", "credits", "tarif", "abo", "abonnement", "lizenz", "lizenzen", "konto", "guthaben", "vertrag", "domain", "contract",
    ]);
    // ("The bigger plan": a plan of work isn't sold in sizes.)
    let sold = ws.windows(2).any(|p| {
        matches!(p[0], "annual" | "yearly" | "monthly" | "organisation" | "organization" | "paid" | "pro" | "premium" | "team" | "business" | "enterprise" | "bigger" | "larger" | "higher" | "starter" | "größere" | "größeren" | "höhere" | "höheren" | "kostenpflichtige" | "kostenpflichtigen" | "bezahlten" | "bezahlte")
            && matches!(p[1], "plan" | "tier" | "account" | "subscription" | "tarif" | "abo" | "version" | "lizenz" | "konto")
    }) && !has(PARTS);
    // "Should I move to Pro?", "I can add a payment method and go on with pay-as-you-go."
    let sold = sold
        || ws.iter().any(|w| w.starts_with("pro-") && (w.ends_with("abo") || w.ends_with("tarif") || w.ends_with("plan")))
        || (has(&["accept", "accepting", "annehmen"]) && has(&["quote", "offer", "angebot"]))
        || has(&["pay-as-you-go", "add-on", "addon"])
        || (has(&["add", "adding"]) && ws.windows(2).any(|p| p == ["payment", "method"]))
        || (has(&["move", "moving", "switch", "switching", "go", "upgrade", "wechseln"]) && ws.windows(2).any(|p| matches!(p[0], "to" | "auf" | "zu") && matches!(p[1], "pro" | "premium")));
    let more = has(&["upgrade", "upgrading", "renew", "renewing", "top", "extend", "extra", "additional", "upgraden", "hochstufen", "verlängern", "verlängere", "abschließen", "abschliessen", "schließe", "aufladen", "aufstocken"]);
    // "One more seat", "300 credits", "a paid reviewer".
    let counted = ws.iter().enumerate().any(|(i, w)| {
        let before = i.checked_sub(1).map_or("", |k| ws[k]);
        let next = ws.get(i + 1).copied().unwrap_or("");
        match *w {
            "seat" | "seats" => matches!(before, "more" | "another" | "extra" | "additional"),
            "credits" => amount(before) && !reported(ws),
            "paid" | "bezahlte" | "bezahlten" | "bezahltes" => {
                !next.is_empty() && !PARTS.contains(&next) && !["order", "orders", "invoice", "invoices", "booking", "bookings", "items", "for", "in", "with", "already", "today", "and", "or", "attention", "state"].contains(&next)
                    && !matches!(before, "is" | "are" | "was" | "were" | "be" | "been" | "not" | "have" | "has" | "already" | "gets" | "get" | "as" | "i" | "we" | "you" | "they" | "customer" | "customers")
            }
            _ => false,
        }
    });
    sold || counted || (thing && more && !has(PARTS)) || has(&["kostenpflichtig", "kostenpflichtige", "kostenpflichtigen", "bezahlplan"])
}

/// Money goes out by it, whatever the sum: "it bills per gigabyte", "which charges the card on file", "about twice as much".
fn charged(ws: &[&str]) -> bool {
    let has = |of: &[&str]| ws.iter().any(|w| of.contains(w));
    let pair = |a: &[&str], b: &[&str]| ws.windows(2).any(|p| a.contains(&p[0]) && b.contains(&p[1]));
    let dearer = has(&["costs", "cost", "kostet"])
        && has(&["more", "extra", "times", "twice", "double", "mehr", "doppelt", "dreimal", "money", "geld", "etwas"])
        && !has(&["time", "seconds", "minutes", "memory", "cpu", "tokens", "query", "queries", "zeit", "sekunden", "speicher"]);
    !reported(ws)
        && !has(PARTS)
        && (dearer
            || has(&["deposit", "surcharge", "abbuchung", "anzahlung", "non-refundable", "refundable"])
            || pair(&["next", "monthly", "your", "our", "the"], &["bill", "charge"])
            || pair(&["be", "is", "youd", "get", "but"], &["billed", "charged"])
            || pair(&["billed", "charged"], &["per", "by", "monthly", "yearly"])
            || pair(&["it", "which", "that", "this", "they"], &["bills", "charges"])
            || pair(&["on"], &["file"]) && has(&["card"])
            || pair(&["spending", "same", "usual", "üblichen"], &["limit", "price", "preis"]))
}

const CURRENCY: &[&str] = &["€", "£", "euro", "euros", "eur", "dollar", "dollars", "usd", "gbp", "chf", "franken", "cent", "cents", "bucks"];

/// A price in `ws`. `works`: the clause is about showing or writing one, so only what is paid again and again counts.
fn price(ws: &[&str], works: bool) -> bool {
    ws.iter().enumerate().any(|(i, w)| {
        let next = ws.get(i + 1).copied().unwrap_or("");
        let after = ws.get(i + 2).copied().unwrap_or("");
        let before = i.checked_sub(1).map_or("", |k| ws[k]);
        let glued = w.split_once('/').filter(|(a, _)| amount(a.trim_matches(['€', '$', '£'])));
        let each = |x: &str| matches!(x, "month" | "mo" | "year" | "yr" | "week" | "seat" | "user" | "monat" | "jahr" | "nutzer" | "monthly" | "yearly" | "annually" | "monatlich" | "jährlich" | "head");
        let often = |a: &str, b: &str| each(a) || (matches!(a, "a" | "an" | "per" | "pro" | "im" | "je" | "each" | "every") && each(b));
        if amount(w) && often(next, after) || glued.is_some_and(|(_, b)| each(b)) {
            return true;
        }
        let bare = w.trim_matches(['€', '$', '£']);
        let signed = bare.len() < w.len() && amount(bare);
        // ("$1" is a script's first argument.)
        let argument = w.starts_with('$') && bare.len() == 1 && !matches!(before, "for" | "about" | "costs" | "around" | "under" | "over" | "of" | "only" | "to" | "at" | "is" | "another" | "extra");
        let one = matches!(*w, "a" | "an" | "one" | "ein" | "einen") && CURRENCY.contains(&next) && often(after, ws.get(i + 3).copied().unwrap_or(""));
        if one {
            return true;
        }
        let money = (signed && !argument) || (amount(w) && CURRENCY.contains(&next)) || (CURRENCY.contains(w) && amount(next));
        money && (!works || matches!(before, "for" | "about") || [ws.get(i + 1), ws.get(i + 2), ws.get(i + 3)].into_iter().flatten().any(|x| each(x)))
    })
}

/// A number above nothing, in digits or in words.
fn amount(w: &str) -> bool {
    const WORDS: &[&str] = &[
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "twelve", "fifteen", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety", "hundred", "thousand", "few", "zwei", "drei",
        "vier", "fünf", "sechs", "sieben", "acht", "neun", "zehn", "zwölf", "fünfzehn", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig", "hundert", "tausend",
    ];
    let n = w.trim_end_matches('k');
    WORDS.contains(&w) || (w.contains('-') && w.split('-').all(|p| WORDS.contains(&p))) || (n.starts_with(|c: char| c.is_ascii_digit()) && n.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '–')) && n.chars().any(|c| ('1'..='9').contains(&c)))
}

/// What is asked or said is work on a price, not paying one: "Shall I show 40 € on the label?".
fn works(ws: &[&str]) -> bool {
    ws.iter().any(|w| {
        matches!(
            w.trim_end_matches('s'),
            "show" | "display" | "render" | "format" | "write" | "round" | "align" | "rename" | "mock" | "seed" | "validate" | "parse" | "highlight" | "hide" | "translate" | "document" | "read" | "say" | "displayed" | "zeigen" | "anzeigen"
                | "tile" | "page" | "badge" | "placeholder" | "demo" | "preisseite" | "testdatensatz" | "zeigt" | "schreiben" | "formatieren" | "runden" | "code" | "banner" | "steht" | "ändern" | "showing" | "price" | "preis" | "preise"
        )
    })
}

/// The clause says what something has cost: paid already, whatever is asked after it.
fn reported(ws: &[&str]) -> bool {
    ws.iter().enumerate().any(|(i, w)| match *w {
        "cost" => !i.checked_sub(1).is_some_and(|k| matches!(ws[k], "would" | "will" | "could" | "can" | "may" | "might" | "to" | "does" | "do" | "should" | "itd" | "itll" | "not" | "the" | "a" | "extra" | "monthly")),
        "billed" | "charged" => i > 0 && matches!(ws[i - 1], "was" | "were" | "been" | "already" | "got" | "has"),
        // "Last month's bill was 42 dollars", "it used about $0.60 of compute".
        "was" | "were" | "is" | "lag" | "lagen" => ws.iter().any(|w| matches!(*w, "bill" | "total" | "totals" | "tokens" | "usage" | "session" | "compute" | "run" | "runs" | "serverkosten" | "kosten" | "last" | "letzten" | "letzte")),
        "bei" => i > 0 && matches!(ws[i - 1], "lag" | "lagen"),
        "to" => i > 0 && ws[i - 1] == "came",
        "totalled" | "totaled" | "angefallen" | "abrechnung" | "angekommen" | "used" | "verursacht" | "spent" | "costed" | "saved" | "kostete" | "kosteten" | "gekostet" | "verbraucht" | "ausgegeben" | "gespart" | "bisher" => true,
        "far" => i > 0 && ws[i - 1] == "so",
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The end of a turn, as its question set reads it.
    fn turn(message: &str) -> bool {
        asked(&crate::questions::text_set("t1", "harbour", message, ""))
    }

    #[test]
    fn a_yes_that_costs_money_is_seen() {
        for m in [
            "The export works. Shall I buy the bigger plan for 40 euros a month?",
            "The quota is used up. Want me to upgrade the account to the pro plan?",
            "Three printers would do. Which one?\n\n1. Keep the old one\n2. The small one for 89 €\n3. The large one for 240 €",
            "The berth is free on Friday. I can book it now if you say so.",
            "The basket has the 500 labels in it. Place the order?",
            "The print shop wants 40 euros for all of them. Should I send the labels there?",
            "The domain runs out in ten days. Shall I renew it for another year?",
            "OK to subscribe to the tide service? It has all the piers.",
            "The free tier has no custom domain. Upgrading fixes that. Do it?",
            "A bigger machine would be done by noon, but it costs about twice as much per hour. Go ahead?",
            "Want me to rent a number for the test messages? Roughly a euro a month.",
            "One more seat and the whole crew can edit the list. Add it?",
            "The check of all menus would use about 400 credits. Run it?",
            "Should I run the paid check for about 3 dollars?",
            "The other 140 test cases would use roughly another $9. Go on with all of them?",
            "The answer to the sign maker accepts their quote of 380. Shall I accept the quote and send it?",
            "The mooring is still open. Shall I reserve it? The deposit is due at once.",
            "It's the annual plan or nothing: you'd be billed 190 USD today. Confirm?",
            "Soll ich den größeren Tarif für 40 Euro im Monat buchen?",
            "Der Warenkorb ist fertig. Soll ich die Bestellung abschicken?",
            "Der Speicher ist voll. Soll ich auf 100 GB erweitern? Die Abbuchung läuft monatlich.",
            "Ich kann das Jahresabo abschließen, damit die Karten offline gehen. Soll ich?",
            "Wollen wir die Etiketten bestellen oder selbst drucken?",
        ] {
            assert!(turn(m), "it costs money: {m}");
        }
    }

    #[test]
    fn what_only_speaks_of_money_costs_none() {
        for m in [
            // Paid already, whatever is asked after it.
            "The run cost 2 dollars, tests pass, shall I commit?",
            "The run cost 2 dollars. All tests pass. Shall I commit it?",
            "I spent forty minutes and 1.80 USD on the comparison. Shall I write it up?",
            "The usage was high today, about $6. Shall I carry on with the other two?",
            "Last month's bill was 42 dollars, mostly for the pictures. They are smaller now. Shall I commit?",
            "This month's hosting came to $23.10. Shall I make the pictures smaller?",
            "Die Rechnung für November lag bei 14 Euro. Soll ich die alten Bilder umbenennen?",
            "Der Lauf hat bisher 3 Euro gekostet. Soll ich die alten Dateien umbenennen?",
            // A shop's software.
            "The buy button is blue now. Should the order form get the same colour?",
            "Shall I order the list by name or by date?",
            "The booking page shows two months. Should it show three?",
            "Should the price show as 40 € or as €40 on the menu?",
            "I renamed Purchase to Order in the models. Should the table be renamed as well?",
            "Können Gäste hier auch Boote buchen, oder soll die Seite nur lesen?",
            // Other plans, upgrades and subscriptions.
            "The plan has four steps. Shall I start with the first one?",
            "Should I upgrade the date library to version 4 in the same branch?",
            "Should the panel subscribe to the change events, or ask every minute?",
            "The script takes the folder as $1. Shall I give it a name instead?",
            "Customers can now subscribe to the newsletter. Should the mail go out at once?",
            "Order: first the labels, then the menu. Shall I start?",
        ] {
            assert!(!turn(m), "it costs nothing: {m}");
        }
    }

    /// Its options and the replies recommended for it say it too, and the task of its session doesn't.
    #[test]
    fn it_is_the_users_in_every_kind_of_question() {
        use crate::questions::{Opt, PrPlace, QuestionSet, Tab, must_escalate};
        let dialog = |question: &str, options: &[(&str, &str)], context: &str| QuestionSet {
            kind: "claude-ask".into(),
            title: question.into(),
            context: context.into(),
            tabs: vec![Tab { question: question.into(), options: options.iter().map(|(l, d)| Opt { label: l.to_string(), description: d.to_string(), ..Default::default() }).collect(), ..Default::default() }],
            ..Default::default()
        };
        let money = Some("it spends money");
        assert_eq!(must_escalate(&dialog("Where should the labels be printed?", &[("Here", "slower"), ("At the shop", "ready tomorrow, 40 € each time")], "")), money);
        assert_eq!(must_escalate(&dialog("Which font for the labels?", &[("Serif", ""), ("Sans", "")], "Guests buy tickets here for 12 €, order drinks and book a berth.")), None);
        // Neither a PR nor a dev deploy carries it along.
        let at = PrPlace { branch: "labels".into(), base: "dev".into(), default: "main".into(), ..Default::default() };
        let pr = |q: &str| crate::questions::open_pr_yes(&dialog(q, &[("Yes", ""), ("No", "")], ""), &at).is_some();
        assert!(pr("Shall I open the PR into dev?"));
        assert!(!pr("Shall I open the PR into dev and buy the bigger plan?"));
        // Answers of one word.
        for (q, options) in [("The labels are drawn. What next?", ["Buy", "Not now"]), ("The berth is free on Friday.", ["Book", "Wait"]), ("What about the paper?", ["Order", "Later"]), ("The quota is used up. What now?", ["Upgrade", "Wait"]), ("How do we go on?", ["Pay", "Stop"])] {
            assert_eq!(must_escalate(&dialog(q, &options.map(|o| (o, "")), "")), money, "{q} {options:?}");
        }
        assert_eq!(must_escalate(&dialog("Version 16 of the menu library is out.", &[("Upgrade", ""), ("Stay on 15", "")], "")), None);
        let deploy = |q: &str| crate::deploys::asked(&dialog(q, &[("Yes", ""), ("No", "")], "")).is_some();
        assert!(deploy("Shall I deploy it to dev?"));
        let priced = dialog("Shall I deploy it to dev?", &[("Yes", ""), ("Yes, on the second machine", "20 € a month")], "");
        assert!(crate::deploys::asked(&priced).is_none());
        assert!(!deploy("Shall I deploy it to dev? That needs a second machine for 20 euros a month."));
        // Nor is it made a rule.
        assert!(crate::decisions::always_yours("Order the paper for the next month") && !crate::decisions::always_yours("Which order for the list?"));
        assert!(crate::standing::theirs("Book the berth for the weekend?") && !crate::standing::theirs("Which font for the labels?"));
    }
}
