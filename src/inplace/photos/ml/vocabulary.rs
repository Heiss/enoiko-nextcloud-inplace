//! The words photos are tagged with.
//!
//! A tag is given when CLIP places the photo clearly nearer to its sentence
//! than to the other sentences here, so the list works as a whole: a broad
//! word next to a narrow one takes tags away from it. After changing it,
//! measure (`inplace/docs/decisions/photo-ml-in-rust.md`, "Tags").

pub struct Label {
    pub en: &'static str,
    pub de: &'static str,
    /// Completes "a photo of …". English, which every encoder knows best.
    pub scene: &'static str,
}

/// Share of the photo's likeness a label must take, over all labels.
const MIN_SHARE: f32 = 0.2;
/// Least cosine similarity. Below it the photo shows none of the labels.
const MIN_SIMILARITY: f32 = 0.22;
/// CLIP's learned temperature.
const SHARPNESS: f32 = 100.0;

/// The labels a photo gets, as indexes into `labels`, best first. All
/// vectors are unit vectors.
pub fn matching(photo: &[f32], labels: &[Vec<f32>]) -> Vec<usize> {
    let near: Vec<f32> = labels
        .iter()
        .map(|l| l.iter().zip(photo).map(|(a, b)| a * b).sum())
        .collect();
    let best = near.iter().copied().fold(f32::MIN, f32::max);
    let weight = |s: f32| (SHARPNESS * (s - best)).exp();
    let total: f32 = near.iter().map(|s| weight(*s)).sum();
    let mut hits: Vec<usize> = (0..labels.len())
        .filter(|i| near[*i] >= MIN_SIMILARITY && weight(near[*i]) / total >= MIN_SHARE)
        .collect();
    hits.sort_by(|a, b| near[*b].total_cmp(&near[*a]));
    hits
}

const fn label(en: &'static str, de: &'static str, scene: &'static str) -> Label {
    Label { en, de, scene }
}

pub const LABELS: &[Label] = &[
    label("beach", "Strand", "a beach"),
    label("sea", "Meer", "the sea"),
    label("lake", "See", "a lake"),
    label("river", "Fluss", "a river"),
    label("waterfall", "Wasserfall", "a waterfall"),
    label("mountains", "Berge", "mountains"),
    label("forest", "Wald", "a forest"),
    label("meadow", "Wiese", "a meadow"),
    label("field", "Feld", "a farm field"),
    label("desert", "Wüste", "a desert"),
    label("garden", "Garten", "a garden"),
    label("park", "Park", "a city park"),
    label("flowers", "Blumen", "flowers"),
    label("tree", "Baum", "a tree"),
    label("mushroom", "Pilz", "a mushroom"),
    label("sunset", "Sonnenuntergang", "a sunset"),
    label("night", "Nacht", "a scene at night"),
    label("snow", "Schnee", "a snowy landscape"),
    label("fog", "Nebel", "fog"),
    label("rainbow", "Regenbogen", "a rainbow"),
    label("starry sky", "Sternenhimmel", "a starry night sky"),
    label("aurora", "Polarlicht", "the northern lights"),
    label("city", "Stadt", "a city skyline"),
    label("street", "Straße", "a street in a city"),
    label("house", "Haus", "a house"),
    label("castle", "Burg", "a castle"),
    label("church", "Kirche", "a church"),
    label("tower", "Turm", "a tower"),
    label("bridge", "Brücke", "a bridge"),
    label("harbour", "Hafen", "a harbour with boats"),
    label("ruins", "Ruine", "ancient ruins"),
    label("monument", "Denkmal", "a monument or statue"),
    label("museum", "Museum", "a museum exhibition"),
    label("market", "Markt", "a market with stalls"),
    label("playground", "Spielplatz", "a playground"),
    label("swimming pool", "Schwimmbad", "a swimming pool"),
    label("zoo", "Zoo", "animals in a zoo"),
    label("aquarium", "Aquarium", "an aquarium"),
    label("stadium", "Stadion", "a stadium"),
    label("construction site", "Baustelle", "a construction site"),
    label("airport", "Flughafen", "an airport"),
    label("train station", "Bahnhof", "a train station"),
    label("living room", "Wohnzimmer", "a living room"),
    label("kitchen", "Küche", "a kitchen"),
    label("bedroom", "Schlafzimmer", "a bedroom"),
    label("bathroom", "Badezimmer", "a bathroom"),
    label("office", "Büro", "an office desk"),
    label("workshop", "Werkstatt", "a workshop with tools"),
    label("restaurant", "Restaurant", "people in a restaurant"),
    label("dog", "Hund", "a dog"),
    label("cat", "Katze", "a cat"),
    label("horse", "Pferd", "a horse"),
    label("cow", "Kuh", "a cow"),
    label("sheep", "Schaf", "sheep"),
    label("goat", "Ziege", "a goat"),
    label("pig", "Schwein", "a pig"),
    label("rabbit", "Kaninchen", "a rabbit"),
    label("bird", "Vogel", "a bird"),
    label("duck", "Ente", "a duck or swan on the water"),
    label("chicken", "Huhn", "a chicken"),
    label("fish", "Fisch", "a fish"),
    label("butterfly", "Schmetterling", "a butterfly"),
    label("insect", "Insekt", "an insect"),
    label("elephant", "Elefant", "an elephant"),
    label("giraffe", "Giraffe", "a giraffe"),
    label("zebra", "Zebra", "a zebra"),
    label("lion", "Löwe", "a lion"),
    label("bear", "Bär", "a bear"),
    label("monkey", "Affe", "a monkey"),
    label("deer", "Reh", "a deer"),
    label("squirrel", "Eichhörnchen", "a squirrel"),
    label("baby", "Baby", "a baby"),
    label("child", "Kind", "a child"),
    label("portrait", "Porträt", "a portrait of a person"),
    label("selfie", "Selfie", "a selfie"),
    label("group photo", "Gruppenfoto", "a group photo of people"),
    label("crowd", "Menschenmenge", "a crowd of people"),
    label("wedding", "Hochzeit", "a wedding"),
    label("birthday", "Geburtstag", "a birthday party"),
    label("Christmas", "Weihnachten", "a christmas tree"),
    label("Easter", "Ostern", "easter eggs"),
    label("carnival", "Karneval", "people in carnival costumes"),
    label("concert", "Konzert", "a concert"),
    label("fireworks", "Feuerwerk", "fireworks"),
    label("campfire", "Lagerfeuer", "a campfire"),
    label("picnic", "Picknick", "a picnic"),
    label("camping", "Camping", "camping with a tent"),
    label("hiking", "Wandern", "people hiking"),
    label("cycling", "Radfahren", "a person riding a bicycle"),
    label("skiing", "Skifahren", "a person skiing"),
    label("snowboarding", "Snowboarden", "a person snowboarding"),
    label("swimming", "Schwimmen", "people swimming"),
    label("surfing", "Surfen", "a person surfing a wave"),
    label("sailing", "Segeln", "a sailing boat"),
    label("climbing", "Klettern", "a person rock climbing"),
    label("football", "Fußball", "people playing soccer"),
    label("tennis", "Tennis", "a person playing tennis"),
    label("baseball", "Baseball", "a baseball game"),
    label("skateboarding", "Skateboarden", "a person skateboarding"),
    label("horse riding", "Reiten", "a person riding a horse"),
    label("running", "Laufen", "people running a race"),
    label("dancing", "Tanzen", "people dancing"),
    label("kite", "Drachen", "a kite flying in the sky"),
    label("car", "Auto", "a car"),
    label("motorcycle", "Motorrad", "a motorcycle"),
    label("bicycle", "Fahrrad", "a bicycle"),
    label("bus", "Bus", "a bus"),
    label("truck", "Lastwagen", "a truck"),
    label("train", "Zug", "a train"),
    label("airplane", "Flugzeug", "an airplane"),
    label("ship", "Schiff", "a ship"),
    label("boat", "Boot", "a small boat"),
    label("food", "Essen", "a plate of food"),
    label("cake", "Kuchen", "a cake"),
    label("pizza", "Pizza", "a pizza"),
    label("bread", "Brot", "bread"),
    label("fruit", "Obst", "fruit"),
    label("vegetables", "Gemüse", "vegetables"),
    label("ice cream", "Eis", "ice cream"),
    label("barbecue", "Grillen", "a barbecue grill with meat"),
    label("coffee", "Kaffee", "a cup of coffee"),
    label("beer", "Bier", "a glass of beer"),
    label("wine", "Wein", "a glass of wine"),
    label("book", "Buch", "books"),
    label("toys", "Spielzeug", "toys"),
    label("teddy bear", "Teddybär", "a teddy bear"),
    label("computer", "Computer", "a computer"),
    label("phone", "Telefon", "a mobile phone"),
    label("television", "Fernseher", "a television"),
    label(
        "musical instrument",
        "Musikinstrument",
        "a musical instrument",
    ),
    label("furniture", "Möbel", "furniture"),
    label("clothing", "Kleidung", "clothes"),
    label("shoes", "Schuhe", "shoes"),
    label("jewellery", "Schmuck", "jewellery"),
    label("art", "Kunst", "a painting"),
    label("drawing", "Zeichnung", "a drawing"),
    label("document", "Dokument", "a scanned document"),
    label("receipt", "Kassenbon", "a receipt"),
    label("handwriting", "Handschrift", "handwritten notes"),
    label(
        "screenshot",
        "Screenshot",
        "a screenshot of a computer or phone",
    ),
    label("whiteboard", "Whiteboard", "a whiteboard with writing"),
    label("map", "Karte", "a map"),
    label("sign", "Schild", "a sign with text"),
    label("QR code", "QR-Code", "a QR code"),
    label("aerial view", "Luftaufnahme", "an aerial view from above"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_in_each_language() {
        for name in [|l: &Label| l.en, |l: &Label| l.de] {
            let mut names: Vec<String> = LABELS.iter().map(|l| name(l).to_lowercase()).collect();
            names.sort();
            let n = names.len();
            names.dedup();
            assert_eq!(names.len(), n);
        }
    }

    #[test]
    fn a_clear_winner_is_tagged_and_a_blur_is_not() {
        let labels = vec![vec![1.0, 0.0], vec![0.0, 1.0], vec![0.0, 0.9]];
        assert_eq!(matching(&[0.3, 0.1], &labels), [0]);
        // Two that share the likeness are both right.
        assert_eq!(matching(&[0.3, 0.3], &labels[..2]), [0, 1]);
        // Nothing here is what the photo shows.
        assert!(matching(&[0.1, 0.1], &labels).is_empty());
    }
}
