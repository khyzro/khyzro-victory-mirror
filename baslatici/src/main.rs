//! Khyzro Launcher.
//! Launches the selected runtime and prepares caches using the same settings.

#![windows_subsystem = "windows"]

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

use eframe::egui;
use serde::{Deserialize, Serialize};

mod env_keys;
mod i18n;
mod launch;
mod launch_defaults;
mod profiles;
mod setup;
mod supersample;
mod theme;
mod warm;

use i18n::{Language, Text};
use launch::{Runtime, Session};
use profiles::{Profile, Runner};

/// Bir ayarın türü ve seçenekleri.
#[derive(Clone)]
enum Kind {
    /// Açık (`1`) / kapalı (`0`).
    Toggle,
    /// Sabit seçenekler: (değer, görünen ad).
    Choice(&'static [(&'static str, Text)]),
    /// Sayı aralığı: en az, en çok, adım.
    Number(f64, f64, f64),
    /// Serbest metin.
    Text,
}

/// Başlatıcının gösterdiği bir ayar.
struct Item {
    key: &'static str,
    label: Text,
    help: Text,
    kind: Kind,
    /// Display value when the runtime chooses its own default.
    fallback: &'static str,
    /// Değişince shader önbelleği yeniden dolar (ilk açılışlarda derleme).
    recompiles: bool,
}

const fn item(
    key: &'static str,
    label: Text,
    help: Text,
    kind: Kind,
    fallback: &'static str,
) -> Item {
    Item {
        key,
        label,
        help,
        kind,
        fallback,
        recompiles: false,
    }
}

const fn shader(
    key: &'static str,
    label: Text,
    help: Text,
    kind: Kind,
    fallback: &'static str,
) -> Item {
    Item {
        key,
        label,
        help,
        kind,
        fallback,
        recompiles: true,
    }
}

const OUTPUTS: &[(&str, Text)] = &[
    ("native", Text("Display resolution", "Ekranın çözünürlüğü")),
    ("1920x1080", Text("1920×1080", "1920×1080")),
    ("2560x1440", Text("2560×1440", "2560×1440")),
    (
        "3440x1440",
        Text("3440×1440 (ultrawide)", "3440×1440 (geniş)"),
    ),
    ("3840x2160", Text("3840×2160", "3840×2160")),
];
const BUFFER_VRAM: &[(&str, Text)] = &[
    ("4096", Text("Up to 4 GB (fastest)", "4 GB'a kadar (en hızlı)")),
    ("3072", Text("Up to 3 GB", "3 GB'a kadar")),
    ("2048", Text("Up to 2 GB", "2 GB'a kadar")),
    ("1024", Text("Up to 1 GB", "1 GB'a kadar")),
    ("512", Text("Up to 512 MB", "512 MB'a kadar")),
];
const EXTRA_VRAM: &[(&str, Text)] = &[
    ("0", Text("Off", "Kapalı")),
    ("1024", Text("Up to 1 GB more", "1 GB'a kadar ek")),
    ("2048", Text("Up to 2 GB more", "2 GB'a kadar ek")),
];
const FSR: &[(&str, Text)] = &[
    (
        "0",
        Text(
            "Off",
            "Kapalı",
        ),
    ),
    ("quality", Text("FSR Quality", "FSR Kalite")),
    ("balanced", Text("FSR Balanced", "FSR Dengeli")),
    ("performance", Text("FSR Performance", "FSR Performans")),
    (
        "ultra-performance",
        Text("FSR Ultra Performance", "FSR Ultra Performans"),
    ),
];
const FSR_VERSION: &[(&str, Text)] = &[
    ("3.1", Text("FSR 3.1", "FSR 3.1")),
    ("4", Text("FSR 4", "FSR 4")),
];
const RT: &[(&str, Text)] = &[
    (
        "nort",
        Text(
            "Off (fastest)",
            "Kapalı (en hızlı)",
        ),
    ),
    ("off", Text("On · game default", "Açık · oyunun ayarı")),
    ("balanced", Text("On · balanced", "Açık · dengeli")),
    ("performance", Text("On · faster", "Açık · daha hızlı")),
];
const LEGACY: &[(&str, Text)] = &[
    (
        "plain",
        Text(
            "Fast (recommended)",
            "Hızlı (önerilen)",
        ),
    ),
    (
        "data",
        Text(
            "Balanced",
            "Dengeli",
        ),
    ),
    (
        "exact",
        Text(
            "Exact (slowest)",
            "Tam (en yavaş)",
        ),
    ),
];
const SUBMIT_PREP: &[(&str, Text)] = &[
    (
        "full",
        Text("On", "Açık"),
    ),
    ("0", Text("Off", "Kapalı")),
];
const SKIP_BINK: &[(&str, Text)] = &[
    (
        "intro",
        Text("Skip the startup logos", "Açılış logolarını atla"),
    ),
    (
        "0",
        Text("Play all videos", "Bütün videoları oynat"),
    ),
];
const CACHE_ITEMS: &[Item] = &[
    item(
        "VICTORY_PIPELINE_BOOK",
        Text("Remember new shaders", "Yeni shader'ları kaydet"),
        Text(
            "Notes the shaders you meet while playing, so that the next preparation can include them. Keep it on.",
            "Oynarken karşılaşılan shader'ları not eder, sonraki hazırlık bunları da kapsar. Açık kalsın.",
        ),
        Kind::Toggle,
        "0",
    ),
    item(
        "VICTORY_LIBRARY_MAP",
        Text("Read the shader archive from disk", "Shader arşivini diskten oku"),
        Text(
            "On: the archive is read from disk as needed. Off: all of it is loaded into RAM. Change it only if the game has trouble starting.",
            "Açık: arşiv gerektikçe diskten okunur. Kapalı: tamamı RAM'e yüklenir. Yalnız oyun açılışta sorun çıkarırsa değiştir.",
        ),
        Kind::Toggle,
        "1",
    ),
];
const NATIVE60_ITEMS: &[Item] = &[
    item(
        "VICTORY_NATIVE60_TAA_SINGLE_TAP",
        Text("Faster anti-aliasing", "Hızlı kenar yumuşatma"),
        Text(
            "Uses a simpler anti-aliasing filter. Faster, with a slightly less clean image in motion.",
            "Daha basit bir kenar yumuşatma kullanır. Daha hızlıdır, hareket halinde görüntü biraz daha az temiz olabilir.",
        ),
        Kind::Toggle,
        "1",
    ),
    item(
        "VICTORY_NATIVE60_CASCADE_1024",
        Text("Lower-resolution sun shadows", "Düşük çözünürlüklü güneş gölgeleri"),
        Text(
            "Faster, with softer and less precise sun shadows.",
            "Daha hızlıdır, güneş gölgeleri daha kaba görünür.",
        ),
        Kind::Toggle,
        "0",
    ),
    item(
        "VICTORY_NATIVE60_AMBIENT_BYPASS",
        Text("Ambient light mode", "Ortam ışığı modu"),
        Text(
            "Where the extra ambient light is calculated. This profile uses it indoors only, which is faster outside.",
            "Ek ortam ışığının nerede hesaplandığı. Bu profil onu yalnız iç mekânlarda kullanır, dışarısı daha hızlı olur.",
        ),
        Kind::Text,
        "interior",
    ),
    item(
        "VICTORY_NATIVE60_TERRAIN_GLINTS_LITE",
        Text("Simpler ground sparkle", "Sade zemin parıltısı"),
        Text(
            "Draws the sparkle on the ground with less work.",
            "Zemindeki parıltıyı daha az işlemle çizer.",
        ),
        Kind::Toggle,
        "1",
    ),
];
const SKY_FILL_ITEMS: &[Item] = &[item(
    "VICTORY_NATIVE60_EXTERIOR_SKY_FILL",
    Text("Night sky fill", "Gece gökyüzü dolgusu"),
    Text(
        "Brightens very dark outdoor areas at night. It also changes the game's own lighting, so 0 (off) is closest to the original. Works with ray tracing off.",
        "Gece dışarıdaki çok karanlık yerleri aydınlatır. Oyunun kendi ışığını da değiştirir, aslına en yakın görüntü 0'dır (kapalı). Işın izleme kapalıyken çalışır.",
    ),
    Kind::Number(0.0, 0.18, 0.005),
    "0",
)];

fn slider_value(value: f64, step: f64) -> String {
    let precision = step
        .to_string()
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    let formatted = format!("{value:.precision$}");
    if precision == 0 {
        formatted
    } else {
        formatted.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

fn display_items() -> Vec<Item> {
    vec![
        item(
            "VICTORY_BORDERLESS",
            Text("Borderless fullscreen", "Kenarsız tam ekran"),
            Text(
                "Fills the whole screen. Off runs the game in a window. AMD's AFMF and Anti-Lag need it on.",
                "Oyun bütün ekranı kaplar. Kapalıyken pencerede çalışır. AMD AFMF ve Anti-Lag için açık olmalı.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_OUTPUT",
            Text("Output resolution", "Çıkış çözünürlüğü"),
            Text(
                "The size of the final image. Normally your monitor's resolution.",
                "Ekrana gelen son görüntünün boyutu. Normalde monitörünün çözünürlüğünü seç.",
            ),
            Kind::Choice(OUTPUTS),
            "3840x2160",
        ),
        item(
            "VICTORY_RENDER_SCALE",
            Text("Internal resolution scale", "İç çözünürlük ölçeği"),
            Text(
                "The size the game is drawn at, relative to the output. 1.0 is native. Lower is faster but softer. Higher, up to 4K, is sharper but much slower. Not used while FSR is on.",
                "Oyunun çizildiği boyut, çıkış çözünürlüğüne göre. 1,0 doğal çözünürlüktür. Düşük değer daha hızlı ama bulanıktır. Yüksek değer (4K'ya kadar) daha net ama çok daha yavaştır. FSR açıkken kullanılmaz.",
            ),
            Kind::Number(0.5, 2.0, 0.05),
            "0.667",
        ),
        item(
            "VICTORY_WINDOWS_BAR_MB",
            Text("Video memory for buffers", "Tamponlar için VRAM"),
            Text(
                "Keeps the scene's geometry data in video memory (VRAM), which raises FPS. Choose less if distant textures turn blurry or video memory fills up. Cards under 15 GB automatically use less.",
                "Sahnenin geometri verisini ekran kartı belleğinde (VRAM) tutar ve FPS'i artırır. Uzaktaki dokular bulanıklaşırsa veya VRAM dolarsa daha azını seç. 15 GB'tan küçük kartlar kendiliğinden daha azını kullanır.",
            ),
            Kind::Choice(BUFFER_VRAM),
            "4096",
        ),
        item(
            "VICTORY_CARD_WINDOWS_MB",
            Text("Extra video memory for buffers", "Tamponlar için ek VRAM"),
            Text(
                "More room for data that does not fit the limit above, for very busy scenes. It gave no extra FPS in our tests and can use more video memory. Keep it off unless you have plenty.",
                "Üstteki sınıra sığmayan veriler için çok kalabalık sahnelerde ek yer açar. Testlerimizde ek FPS sağlamadı ve daha fazla ekran kartı belleği kullanabilir. VRAM'in bol değilse kapalı kalsın.",
            ),
            Kind::Choice(EXTRA_VRAM),
            "0",
        ),
        item(
            "VICTORY_FSR_4K",
            Text("FSR upscaling", "FSR ölçekleme"),
            Text(
                "Draws the game at a lower resolution and enlarges it with AMD FSR. Quality looks best, Ultra Performance is the fastest.",
                "Oyunu daha düşük çözünürlükte çizip AMD FSR ile büyütür. En iyi görüntü Kalite'de, en yüksek hız Ultra Performans'tadır.",
            ),
            Kind::Choice(FSR),
            "0",
        ),
        item(
            "VICTORY_FSR_VERSION",
            Text("FSR version", "FSR sürümü"),
            Text(
                "FSR 4 needs a Radeon RX 9000 series card. Choose FSR 3.1 for every other card.",
                "FSR 4 için Radeon RX 9000 serisi kart gerekir. Diğer bütün kartlarda FSR 3.1'i seç.",
            ),
            Kind::Choice(FSR_VERSION),
            "3.1",
        ),
        item(
            "VICTORY_FSR_FRAMEGEN",
            Text("FSR frame generation", "FSR kare üretimi"),
            Text(
                "Adds generated frames between the real ones for smoother motion. It does not make controls more responsive. Needs FSR upscaling.",
                "Gerçek karelerin arasına üretilmiş kareler ekler, hareket daha akıcı görünür. Kontrol tepkisini hızlandırmaz. FSR ölçekleme açık olmalıdır.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_FSR_FRAMEGEN_ASYNC",
            Text("Run frame generation in parallel", "Kare üretimini paralel çalıştır"),
            Text(
                "Generates frames alongside the game's own graphics work. Turn it off if the game crashes with frame generation on.",
                "Kareleri oyunun grafik işiyle aynı anda üretir. Kare üretimi açıkken oyun çökerse bunu kapat.",
            ),
            Kind::Toggle,
            "1",
        ),
        item(
            "VICTORY_RT_PRESET",
            Text("Ray tracing", "Işın izleme"),
            Text(
                "More accurate light, mostly visible indoors, at a large FPS cost.",
                "Işığı daha doğru hesaplar, en çok iç mekânlarda fark edilir. FPS'i belirgin düşürür.",
            ),
            Kind::Choice(RT),
            "nort",
        ),
        item(
            "VICTORY_LOD_SCALE",
            Text("Detail distance", "Detay mesafesi"),
            Text(
                "How far away full detail is kept. 1.0 is the game's own distance. Lower is faster, but trees and buildings simplify closer to you.",
                "Nesnelerin ne kadar uzağa kadar ayrıntılı kaldığı. 1,0 oyunun kendi mesafesidir. Düşük değer daha hızlıdır ama ağaç ve binalar daha yakında sadeleşir.",
            ),
            Kind::Number(0.05, 1.0, 0.05),
            "oyunun",
        ),
        item(
            "VICTORY_SMALL_CULL",
            Text("Hide small distant objects", "Uzaktaki küçük nesneleri gizle"),
            Text(
                "Higher values hide small distant objects sooner and raise FPS. 1.0 is the game's own value.",
                "Yüksek değer uzaktaki küçük nesneleri daha erken gizler ve FPS'i artırır. 1,0 oyunun kendi değeridir.",
            ),
            Kind::Number(0.25, 16.0, 0.25),
            "1.0",
        ),
        item(
            "VICTORY_VEHICLE_LOD_BIAS",
            Text("Simplify distant vehicles", "Uzaktaki araçları sadeleştir"),
            Text(
                "Higher values use simpler models for distant traffic, which helps in busy streets. 0 is the game's own behavior, 0.5 to 1.25 is a good range.",
                "Yüksek değer uzak trafikte daha sade araç modelleri kullanır, kalabalık caddelerde hız kazandırır. 0 oyunun kendi davranışıdır, 0,5–1,25 iyi bir aralıktır.",
            ),
            Kind::Number(0.0, 3.0, 0.25),
            "0",
        ),
        item(
            "VICTORY_GLASS_SSR",
            Text("Reflections on glass", "Camlarda yansıma"),
            Text(
                "Adds reflections to windows and other glass. It can lower FPS a little.",
                "Pencere ve diğer camlara yansıma ekler. FPS'i biraz düşürebilir.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_AMBIENT_WINDOW_AIR",
            Text("Limit light from windows", "Pencereden gelen ışığı sınırla"),
            Text(
                "Keeps rooms from becoming too bright around windows.",
                "Odaların pencere çevresinde fazla parlamasını önler.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_AMBIENT_AIR",
            Text("Indoor ambient light", "İç mekân ortam ışığı"),
            Text(
                "Extra light inside rooms. 0 keeps the game's own lighting.",
                "Odalara eklenen ek ışık. 0, oyunun kendi ışığını korur.",
            ),
            Kind::Number(0.0, 4.0, 0.05),
            "1.5",
        ),
        item(
            "VICTORY_FRAME_INTERVAL_MS",
            Text("Frame limit (milliseconds)", "Kare sınırı (milisaniye)"),
            Text(
                "The shortest time between two frames. 0 is unlimited, 33 is about 30 FPS, 16 is about 60 FPS.",
                "İki kare arasındaki en kısa süre. 0 sınırsız, 33 yaklaşık 30 FPS, 16 yaklaşık 60 FPS demektir.",
            ),
            Kind::Number(0.0, 100.0, 1.0),
            "0",
        ),
        item(
            "VICTORY_WINDOW_MAX",
            Text("Largest window size", "En büyük pencere boyutu"),
            Text(
                "Used only when borderless fullscreen is off. Width x height, for example 1920x1080.",
                "Yalnız kenarsız tam ekran kapalıyken kullanılır. Genişlik x yükseklik, örneğin 1920x1080.",
            ),
            Kind::Text,
            "2400x1350",
        ),
        item(
            "VICTORY_SKIP_BINK",
            Text("Skip videos", "Videoları atla"),
            Text(
                "Starts faster by skipping the logo videos.",
                "Logo videolarını atlayarak oyunu daha çabuk açar.",
            ),
            Kind::Choice(SKIP_BINK),
            "intro",
        ),
    ]
}

/// The display page's groups, in order. Every item of [`display_items`] is
/// in one.
const DISPLAY_SECTIONS: &[(Text, &[&str])] = &[
    (
        Text("Screen and resolution", "Ekran ve çözünürlük"),
        &["VICTORY_BORDERLESS", "VICTORY_OUTPUT", "VICTORY_RENDER_SCALE"],
    ),
    (
        Text("FSR and frame generation", "FSR ve kare üretimi"),
        &["VICTORY_FSR_4K", "VICTORY_FSR_VERSION", "VICTORY_FSR_FRAMEGEN", "VICTORY_FSR_FRAMEGEN_ASYNC"],
    ),
    (
        Text("Video memory", "Ekran kartı belleği"),
        &["VICTORY_WINDOWS_BAR_MB", "VICTORY_CARD_WINDOWS_MB"],
    ),
    (
        Text("Detail", "Detay"),
        &["VICTORY_LOD_SCALE", "VICTORY_SMALL_CULL", "VICTORY_VEHICLE_LOD_BIAS"],
    ),
    (
        Text("Lighting and reflections", "Işık ve yansıma"),
        &["VICTORY_RT_PRESET", "VICTORY_GLASS_SSR", "VICTORY_AMBIENT_WINDOW_AIR", "VICTORY_AMBIENT_AIR"],
    ),
    (
        Text("Other", "Diğer"),
        &["VICTORY_FRAME_INTERVAL_MS", "VICTORY_WINDOW_MAX", "VICTORY_SKIP_BINK"],
    ),
];

fn hud_items() -> Vec<Item> {
    vec![
        item(
            "VICTORY_OVERLAY",
            Text("In-game menu and performance display", "Oyun içi menü ve performans göstergesi"),
            Text(
                "With this on, press F1 in the game for the settings menu and F3 for FPS and hardware information.",
                "Açıkken oyunda F1 ayar menüsünü, F3 ise FPS ve donanım bilgilerini gösterir.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_PANEL",
            Text("Show the F3 display at start", "F3 göstergesini açılışta göster"),
            Text(
                "The performance display is visible as soon as the game starts, without pressing F3.",
                "Performans göstergesi F3'e basmadan, oyun açılır açılmaz görünür.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_HUD_CPU_RAM",
            Text("CPU and RAM in the F3 display", "F3 göstergesinde CPU ve RAM"),
            Text(
                "Also shows processor and memory use.",
                "İşlemci ve bellek kullanımını da gösterir.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_HUD_DEV",
            Text("Developer information in the F3 display", "F3 göstergesinde geliştirici bilgileri"),
            Text(
                "Extra technical lines, useful for bug reports.",
                "Hata bildirirken işe yarayan ek teknik satırlar.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_MOUSE_SENS",
            Text("Mouse sensitivity", "Fare hassasiyeti"),
            Text(
                "1.0 is normal. Higher turns the camera faster.",
                "1,0 normaldir. Yüksek değer kamerayı daha hızlı döndürür.",
            ),
            Kind::Number(0.1, 4.0, 0.05),
            "1.0",
        ),
        item(
            "VICTORY_MOUSE_DEADZONE",
            Text("Small mouse movements", "Küçük fare hareketleri"),
            Text(
                "Raise it a little if small mouse movements do not turn the camera. Lower it if the camera drifts by itself.",
                "Küçük fare hareketleri kamerayı döndürmüyorsa biraz artır. Kamera kendiliğinden kayıyorsa azalt.",
            ),
            Kind::Number(0.0, 0.6, 0.01),
            "0.22",
        ),
        item(
            "VICTORY_MOUSE_CURVE",
            Text("Mouse response curve", "Fare tepki eğrisi"),
            Text(
                "1.0 is even. Lower values make small movements turn the camera more.",
                "1,0 eşit tepki verir. Düşük değer küçük hareketlerin etkisini artırır.",
            ),
            Kind::Number(0.2, 2.0, 0.05),
            "1.0",
        ),
    ]
}

fn experimental_items() -> Vec<Item> {
    vec![
        item(
            "VICTORY_THIN_PRODUCERS_FREE",
            Text("Faster scene preparation", "Daha hızlı sahne hazırlığı"),
            Text(
                "Prepares the visibility work without extra waiting. Keep it on. Turn it off if leaves or objects flicker.",
                "Görünürlük işlerini ek bekleme olmadan hazırlar. Açık kalsın. Yapraklar veya nesneler titrerse kapat.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_FRONT_FAST_WIDE",
            Text("Parallel memory check", "Paralel bellek denetimi"),
            Text(
                "Splits a memory check over several threads. It was slower in our tests. Keep it off.",
                "Bir bellek denetimini birden fazla iş parçacığına böler. Testlerimizde daha yavaştı. Kapalı kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_LEGACY_MUL",
            Text("Shader math accuracy", "Shader hesap doğruluğu"),
            Text(
                "Fast suits almost every scene. If you see black patches, choose Balanced, then Exact.",
                "Hızlı, neredeyse her sahne için yeterlidir. Siyah lekeler görürsen önce Dengeli'yi, sonra Tam'ı seç.",
            ),
            Kind::Choice(LEGACY),
            "exact",
        ),
        shader(
            "VICTORY_CVT_LEAN",
            Text("Simpler number conversion", "Sade sayı dönüşümü"),
            Text(
                "Shortens a calculation in shaders. The image does not change. Keep it on.",
                "Shader'lardaki bir hesabı kısaltır. Görüntü değişmez. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_CUBE_LEAN",
            Text("Simpler reflection math", "Sade yansıma hesabı"),
            Text(
                "Shortens the math for environment reflections. The image does not change. Keep it on.",
                "Çevre yansımalarının hesabını kısaltır. Görüntü değişmez. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_CUBE_DIRECT",
            Text("Direct reflection lookup", "Doğrudan yansıma okuma"),
            Text(
                "Reads environment reflections in fewer steps. Keep it on.",
                "Çevre yansımalarını daha az adımda okur. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_CUBE_NEG",
            Text("Direct lookup in more shaders", "Doğrudan okumayı genişlet"),
            Text(
                "Uses the setting above in more shaders. Keep it on.",
                "Üstteki ayarı daha fazla shader'da kullanır. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_SHADER_REPLACE",
            Text("Replacement shader folder", "Hazır shader klasörü"),
            Text(
                "Folder with hand-written replacement shaders. Leave it as it is unless you have such a folder. 0 turns it off.",
                "Elle yazılmış hazır shader'ların klasörü. Böyle bir klasörün yoksa olduğu gibi bırak. 0 yazmak kapatır.",
            ),
            Kind::Text,
            "",
        ),
        shader(
            "VICTORY_LOOP_EXIT",
            Text("Faster shader loops", "Daha hızlı shader döngüleri"),
            Text(
                "Makes long shaders faster. Keep it on.",
                "Uzun shader'ları hızlandırır. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        shader(
            "VICTORY_SKIP_FORWARD",
            Text("Remove empty shader steps", "Boş shader adımlarını kaldır"),
            Text(
                "Works together with Faster shader loops. Keep it on.",
                "Daha hızlı shader döngüleri ile birlikte çalışır. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_SKIP_EMPTY_LISTS",
            Text("Skip empty graphics work", "Boş grafik işlerini atla"),
            Text(
                "Leaves out work lists with nothing in them. No gain was measured. Keep it off.",
                "İçi boş iş listelerini göndermez. Kazanç ölçülmedi. Kapalı kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_SUBMIT_PREP",
            Text("Prepare frames early", "Kareleri erken hazırla"),
            Text(
                "Prepares each frame's data ahead of time to reduce waiting. Keep it on.",
                "Her karenin verisini önceden hazırlayarak beklemeyi azaltır. Açık kalsın.",
            ),
            Kind::Choice(SUBMIT_PREP),
            "full",
        ),
        item(
            "VICTORY_LANE_CORE",
            Text("Dedicated CPU core for graphics", "Grafik için ayrı işlemci çekirdeği"),
            Text(
                "Gives the thread that feeds the graphics card a core of its own. Try turning it off on processors with few cores.",
                "Ekran kartını besleyen iş parçacığına ayrı bir çekirdek verir. Az çekirdekli işlemcilerde kapatmayı deneyebilirsin.",
            ),
            Kind::Toggle,
            "1",
        ),
        item(
            "VICTORY_PREP_LIGHT_HOLDS",
            Text("Lighter locking", "Hafif kilitleme"),
            Text(
                "Changes how early preparation waits for memory. It was slower in our tests. Keep it off.",
                "Erken hazırlığın belleği bekleme biçimini değiştirir. Testlerimizde daha yavaştı. Kapalı kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_SCRATCH_CARD",
            Text("Temporary data in VRAM", "Geçici veriler VRAM'de"),
            Text(
                "Keeps short-lived graphics data in video memory. Keep it on.",
                "Kısa ömürlü grafik verilerini ekran kartı belleğinde tutar. Açık kalsın.",
            ),
            Kind::Toggle,
            "0",
        ),
        item(
            "VICTORY_THIN_THREADS",
            Text("Graphics worker threads", "Grafik iş parçacığı sayısı"),
            Text(
                "How many CPU threads prepare the graphics commands. 16 was best on a 16-core processor. On smaller ones, try fewer.",
                "Grafik komutlarını hazırlayan işlemci iş parçacığı sayısı. 16 çekirdekli işlemcide en iyisi 16 oldu. Daha küçük işlemcilerde daha azını dene.",
            ),
            Kind::Number(4.0, 32.0, 1.0),
            "12",
        ),
        item(
            "VICTORY_GUARD_HOT",
            Text("Frequently changed memory (ms)", "Sık değişen bellek (ms)"),
            Text(
                "How long busy memory is left alone before it is checked again. The default suits almost everyone.",
                "Sık değişen belleğin yeniden denetlenmeden önce bekletildiği süre. Varsayılan değer neredeyse herkese uygundur.",
            ),
            Kind::Number(100.0, 1000.0, 100.0),
            "500",
        ),
        item(
            "VICTORY_CARD_BUFFERS_MIN_KB",
            Text("Smallest buffer kept in VRAM (KB)", "VRAM'e alınan en küçük tampon (KB)"),
            Text(
                "Data blocks at least this large go to video memory. Lower puts more of them there. The default suits almost everyone.",
                "En az bu büyüklükteki veri blokları ekran kartı belleğine alınır. Düşük değer daha fazlasını oraya taşır. Varsayılan değer neredeyse herkese uygundur.",
            ),
            Kind::Number(16.0, 4096.0, 16.0),
            "4096",
        ),
    ]
}

/// Kaydedilen seçimler: yalnız değiştirilen ayarlar.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Saved {
    #[serde(default, skip_serializing_if = "Language::is_default")]
    language: Language,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    game_directory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Runner::is_default")]
    runner: Runner,
    // Older files omit this field when they use Custom settings.
    #[serde(default, skip_serializing_if = "Profile::is_default")]
    profile: Profile,
    #[serde(default)]
    overrides: BTreeMap<String, String>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            language: Language::default(),
            game_directory: None,
            runner: Runner::Player,
            profile: Profile::Default,
            overrides: BTreeMap::new(),
        }
    }
}

/// `tuslar.txt`'nin bir satırı.
#[derive(Clone)]
enum KeyLine {
    Other(String),
    Bind {
        key: String,
        button: String,
        note: String,
    },
}

const BUTTONS: &[&str] = &[
    "A", "B", "X", "Y", "LB", "RB", "LS", "RS", "Up", "Down", "Left", "Right", "Menu", "View",
];
const RESERVED: &[&str] = &["W", "A", "S", "D", "I", "J", "K", "L", "Z", "C"];

fn key_names() -> Vec<String> {
    let mut v: Vec<String> = ('A'..='Z').map(|c| c.to_string()).collect();
    v.extend(('0'..='9').map(|c| c.to_string()));
    v.extend((1..=12).map(|n| format!("F{n}")));
    for k in [
        "Space",
        "Enter",
        "Esc",
        "Tab",
        "Backspace",
        "\"",
        "LShift",
        "RShift",
        "LCtrl",
        "RCtrl",
        "LAlt",
        "RAlt",
        "CapsLock",
        "Up",
        "Down",
        "Left",
        "Right",
    ] {
        v.push(k.to_owned());
    }
    v
}

fn read_keys(path: &Path) -> Vec<KeyLine> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with('#') || !t.contains('=') {
                return KeyLine::Other(l.to_owned());
            }
            let (body, note) = match l.split_once('#') {
                Some((b, n)) => (b, n.trim().to_owned()),
                None => (l, String::new()),
            };
            match body.split_once('=') {
                Some((k, b)) => KeyLine::Bind {
                    key: k.trim().to_owned(),
                    button: b.trim().to_owned(),
                    note,
                },
                None => KeyLine::Other(l.to_owned()),
            }
        })
        .collect()
}

fn write_keys(path: &Path, lines: &[KeyLine]) -> std::io::Result<()> {
    let mut out = String::new();
    for l in lines {
        match l {
            KeyLine::Other(s) => out.push_str(s),
            KeyLine::Bind { key, button, note } => {
                let s = format!("{key:<9} = {button:<7}");
                out.push_str(s.trim_end());
                if !note.is_empty() {
                    out.push_str(&format!(
                        "{}# {note}",
                        if s.len() < 18 {
                            " ".repeat(18 - s.trim_end().len())
                        } else {
                            " ".to_owned()
                        }
                    ));
                }
            }
        }
        out.push('\n');
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, out)
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Home,
    Display,
    Controls,
    Cache,
    Experimental,
    Advanced,
}

impl Tab {
    const ALL: [Self; 6] = [
        Self::Home,
        Self::Display,
        Self::Controls,
        Self::Cache,
        Self::Experimental,
        Self::Advanced,
    ];

    fn label(self, language: Language) -> &'static str {
        match self {
            Self::Home => language.tr("Home", "Ana ekran"),
            Self::Display => language.tr("Display", "Görüntü"),
            Self::Controls => language.tr("Controls", "Kontroller"),
            Self::Cache => language.tr("Cache", "Önbellek"),
            Self::Experimental => language.tr("Experimental", "Deneysel"),
            Self::Advanced => language.tr("Advanced", "Gelişmiş"),
        }
    }
}

struct App {
    root: PathBuf,
    detected_game_directory: Option<PathBuf>,
    runtime: Runtime,
    saved: Saved,
    saved_on_disk: Saved,
    display: Vec<Item>,
    hud: Vec<Item>,
    experimental: Vec<Item>,
    keys: Vec<KeyLine>,
    keys_dirty: bool,
    names: Vec<String>,
    tab: Tab,
    status: String,
    advanced_key: String,
    advanced_value: String,
    saved_shader: BTreeMap<String, String>,
    art: Option<egui::TextureHandle>,
    game: Option<Child>,
    warm: Option<warm::Job>,
    warm_log: Option<PathBuf>,
    warm_tail: String,
    warm_message: String,
    warm_tone: egui::Color32,
    warm_updated: Option<Instant>,
}

fn settings_path(root: &Path) -> PathBuf {
    setup::launcher_data_dir(root).join("ayarlar.json")
}

fn keymap_path(root: &Path) -> PathBuf {
    setup::default_keymap_path(root)
}

/// Oyun açık mı (`victory.exe`).
fn game_running() -> bool {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq victory.exe", "/NH"])
        .creation_flags(NO_WINDOW)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("victory.exe")
        })
        .unwrap_or(false)
}

impl App {
    fn new(art: Option<egui::TextureHandle>) -> Self {
        let workspace = setup::find_root();
        let root = workspace.clone().unwrap_or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| PathBuf::from("."))
        });
        let (mut saved, status) = match std::fs::read_to_string(settings_path(&root)) {
            Ok(text) => match serde_json::from_str::<Saved>(&text) {
                Ok(mut saved) => {
                    saved.overrides = env_keys::canonicalize(saved.overrides);
                    (saved, String::new())
                }
                Err(e) => (
                    Saved::default(),
                    format!("Could not read settings. Using defaults. {e}"),
                ),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Saved::default(), String::new()),
            Err(e) => (Saved::default(), format!("Could not read settings. {e}")),
        };
        if !saved.runner.available(&root) && saved.runner != Runner::Player {
            saved.runner = Runner::Player;
        }
        if !saved.profile.supported_by(saved.runner) {
            saved.profile = Profile::Default;
        }
        let saved_shader = saved.overrides.clone();
        let status = if workspace.is_none() {
            saved
                .language
                .tr(
                    "Launcher runtime files were not found.",
                    "Başlatıcının çalışma dosyaları bulunamadı.",
                )
                .to_owned()
        } else if let Err(error) = setup::ensure_default_keymap(&root) {
            format!(
                "{} {error}",
                saved.language.tr(
                    "Could not create the default keymap.",
                    "Varsayılan tuş haritası oluşturulamadı."
                )
            )
        } else {
            status
        };
        Self {
            detected_game_directory: setup::detect_game_directory(&root),
            runtime: Runtime::load(&root),
            keys: read_keys(&keymap_path(&root)),
            saved_on_disk: saved.clone(),
            saved,
            display: display_items(),
            hud: hud_items(),
            experimental: experimental_items(),
            keys_dirty: false,
            names: key_names(),
            tab: match std::env::var("GTA6_BASLATICI_SEKME").as_deref() {
                Ok("kontroller") => Tab::Controls,
                Ok("deneysel") => Tab::Experimental,
                Ok("gelismis") => Tab::Advanced,
                Ok("goruntu") => Tab::Display,
                Ok("onbellek") => Tab::Cache,
                _ => Tab::Home,
            },
            status,
            advanced_key: String::new(),
            advanced_value: String::new(),
            saved_shader,
            art,
            game: None,
            warm: None,
            warm_log: None,
            warm_tail: String::new(),
            warm_message: String::new(),
            warm_tone: theme::MUTED,
            warm_updated: None,
            root,
        }
    }

    fn dirty(&self) -> bool {
        self.keys_dirty || self.saved != self.saved_on_disk
    }

    fn write_settings(&self, choices: &Saved) -> std::io::Result<()> {
        let path = settings_path(&self.root);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temp = path.with_extension(format!("{}.tmp", std::process::id()));
        let serialized = serde_json::to_vec_pretty(choices)?;
        let result = std::fs::write(&temp, serialized).and_then(|()| std::fs::rename(&temp, &path));
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result
    }

    fn save(&mut self) -> std::io::Result<()> {
        if self.saved != self.saved_on_disk {
            self.write_settings(&self.saved)?;
            self.saved_on_disk = self.saved.clone();
        }
        if self.keys_dirty {
            write_keys(&keymap_path(&self.root), &self.keys)?;
            self.keys_dirty = false;
        }
        self.status = self
            .saved
            .language
            .tr("Settings saved.", "Ayarlar kaydedildi.")
            .to_owned();
        Ok(())
    }

    fn change_language(&mut self, language: Language) {
        if self.saved.language == language {
            return;
        }
        self.saved.language = language;
        let choices = Saved {
            language,
            ..self.saved_on_disk.clone()
        };
        match self.write_settings(&choices) {
            Ok(()) => {
                self.saved_on_disk.language = language;
                self.status.clear();
            }
            Err(error) => {
                let message = language.tr("Could not save the language.", "Dil kaydedilemedi.");
                self.status = format!("{message} {error}");
            }
        }
    }

    fn game_directory(&self) -> Option<PathBuf> {
        self.saved
            .game_directory
            .as_deref()
            .filter(|path| !path.as_os_str().is_empty())
            .or_else(|| {
                self.saved
                    .overrides
                    .get(env_keys::canonical("VICTORY_GAME_DIR"))
                    .filter(|path| !path.is_empty())
                    .or_else(|| {
                        self.runtime
                            .base
                            .get(env_keys::canonical("VICTORY_GAME_DIR"))
                            .filter(|path| !path.is_empty())
                    })
                    .map(Path::new)
            })
            .map(|path| self.root.join(path))
            .or_else(|| self.detected_game_directory.clone())
    }

    fn valid_game_directory(&self) -> Result<PathBuf, String> {
        let lang = self.saved.language;
        let directory = self.game_directory().ok_or_else(|| {
            lang.tr("Select the game folder first.", "Önce oyun klasörünü seç.")
                .to_owned()
        })?;
        setup::validate_game_directory(&directory).map_err(|_| {
            format!(
                "{} {} ({})",
                lang.tr(
                    "The game folder must contain",
                    "Oyun klasörü şu dosyayı içermeli"
                ),
                setup::GAME_EXECUTABLE,
                directory.display()
            )
        })
    }

    fn set_game_directory(&mut self, directory: &Path) -> Result<(), String> {
        let lang = self.saved.language;
        let directory = setup::validate_game_directory(directory).map_err(|_| {
            format!(
                "{} {} ({})",
                lang.tr(
                    "Select the folder containing",
                    "Şu dosyanın bulunduğu klasörü seç"
                ),
                setup::GAME_EXECUTABLE,
                directory.display()
            )
        })?;
        let choices = Saved {
            game_directory: Some(directory.clone()),
            ..self.saved_on_disk.clone()
        };
        self.write_settings(&choices).map_err(|error| {
            format!(
                "{} {error}",
                lang.tr(
                    "Could not save the game folder.",
                    "Oyun klasörü kaydedilemedi."
                )
            )
        })?;
        self.saved.game_directory = Some(directory);
        self.saved_on_disk.game_directory = choices.game_directory;
        Ok(())
    }

    /// Oyuna gidecek ortam değişkenleri.
    fn environment(&self) -> BTreeMap<String, String> {
        let mut env = self.runtime.base.clone();
        env.extend(self.saved.overrides.clone());
        env.remove(env_keys::canonical("VICTORY_RUNNER"));
        // Işın izleme açıksa BVH oluşturucu da açılır.
        if let Some(rt) = env.get(env_keys::canonical("VICTORY_RT_PRESET"))
            && rt != "nort"
        {
            env.entry(env_keys::canonical("VICTORY_BVH_BUILDER").to_owned())
                .or_insert_with(|| "1".to_owned());
        }
        env.entry(env_keys::canonical("VICTORY_KEYMAP").to_owned())
            .or_insert_with(|| keymap_path(&self.root).display().to_string());
        let ffx = setup::fidelityfx_directory(&self.root);
        if ffx.join("amd_fidelityfx_upscaler_dx12.dll").is_file() {
            env.entry(env_keys::canonical("VICTORY_FIDELITYFX_DIR").to_owned())
                .or_insert_with(|| ffx.display().to_string());
        }
        env
    }

    fn session(&self, directory: PathBuf) -> std::io::Result<Session> {
        Session::new(
            &self.root,
            self.saved.runner,
            self.saved.profile,
            directory,
            &self.runtime,
            &self.environment(),
        )
    }

    fn effective(&self, key: &str) -> &str {
        let key = env_keys::canonical(key);
        self.saved
            .profile
            .fixed(key, self.saved.runner)
            .or_else(|| self.saved.overrides.get(key).map(String::as_str))
            .or_else(|| self.runtime.base.get(key).map(String::as_str))
            .or_else(|| self.saved.profile.default_value(key, self.saved.runner))
            .or_else(|| self.runtime.defaults.get(key).map(String::as_str))
            .unwrap_or_default()
    }

    /// Birlikte anlamsız seçimler.
    fn conflicts(&self) -> Vec<&'static str> {
        let lang = self.saved.language;
        let env = self.environment();
        let get = |k: &str| self.effective(k);
        let mut v = Vec::new();
        if get("VICTORY_FSR_FRAMEGEN") == "1" && matches!(get("VICTORY_FSR_4K"), "" | "0") {
            v.push(lang.tr(
                "Enable FSR upscaling to use frame generation.",
                "Kare üretimi için FSR ölçeklemeyi de aç.",
            ));
        }
        if !matches!(get("VICTORY_FSR_4K"), "" | "0")
            && get("VICTORY_RENDER_SCALE").parse::<f64>().is_ok_and(|scale| scale > 1.0)
        {
            v.push(lang.tr(
                "FSR sets the internal resolution. Turn FSR upscaling off to use a scale above 1.0.",
                "FSR açıkken iç çözünürlüğü FSR belirler. 1,0 üstü ölçek için FSR ölçeklemeyi kapat.",
            ));
        }
        if get("VICTORY_FSR_4K") != "0"
            && !get("VICTORY_FSR_4K").is_empty()
            && !env.contains_key(env_keys::canonical("VICTORY_FIDELITYFX_DIR"))
        {
            v.push(lang.tr(
                "The optional FidelityFX files are missing.",
                "İsteğe bağlı FidelityFX dosyaları bulunamadı.",
            ));
        }
        v
    }

    fn launch(&mut self) {
        let lang = self.saved.language;
        if self.game.is_some() || self.warm.is_some() || game_running() {
            self.status = lang
                .tr(
                    "The game or a cache warmup is already running.",
                    "Oyun veya önbellek hazırlığı zaten çalışıyor.",
                )
                .to_owned();
            return;
        }
        if !self.saved.runner.path(&self.root).is_file() {
            self.status = lang
                .tr(
                    "The selected game build could not be found.",
                    "Seçilen oyun sürümü bulunamadı.",
                )
                .to_owned();
            return;
        }
        let directory = match self.valid_game_directory() {
            Ok(directory) => directory,
            Err(message) => {
                self.status = message;
                self.tab = Tab::Home;
                return;
            }
        };
        if self.dirty()
            && let Err(error) = self.save()
        {
            self.status = format!(
                "{} {error}",
                lang.tr("Could not save settings.", "Ayarlar kaydedilemedi.")
            );
            return;
        }
        match self.session(directory).and_then(|session| session.play()) {
            Ok((child, log_path)) => {
                self.game = Some(child);
                self.status = format!(
                    "{} {}",
                    lang.tr("Starting the game. Log:", "Oyun başlatılıyor. Günlük:"),
                    log_path.display(),
                );
                self.saved_shader = self.saved.overrides.clone();
            }
            Err(error) => {
                self.status = format!(
                    "{} {error}",
                    lang.tr("Could not start the game.", "Oyun başlatılamadı.")
                )
            }
        }
    }

    fn item_row(saved: &mut Saved, runtime: &Runtime, it: &Item, ui: &mut egui::Ui) {
        let lang = saved.language;
        let key = env_keys::canonical(it.key);
        let fixed = saved.profile.fixed(key, saved.runner);
        let default = runtime
            .base
            .get(key)
            .map(String::as_str)
            .or_else(|| saved.profile.default_value(key, saved.runner))
            .or_else(|| runtime.defaults.get(key).map(String::as_str))
            .unwrap_or(it.fallback);
        let current = saved.overrides.get(key).cloned();
        let changed = current.is_some();
        let value = fixed.or(current.as_deref()).unwrap_or(default);
        ui.columns(2, |columns| {
            let [description, control] = columns else {
                unreachable!()
            };
            description.label(egui::RichText::new(it.label.get(lang)).strong().color(
                if changed && fixed.is_none() {
                    theme::PINK
                } else {
                    theme::INK
                },
            ));
            let help = it.help.get(lang);
            if !help.is_empty() {
                description.label(egui::RichText::new(help).color(theme::MUTED).small());
            }
            if changed && !runtime.passed.contains(key) {
                description.colored_label(
                    theme::AMBER,
                    lang.tr(
                        "The launcher does not forward this setting.",
                        "Başlatıcı bu ayarı aktarmıyor.",
                    ),
                );
            }
            if fixed.is_some() {
                let shown = match &it.kind {
                    Kind::Toggle => {
                        if value == "1" {
                            lang.tr("On", "Açık")
                        } else {
                            lang.tr("Off", "Kapalı")
                        }
                    }
                    Kind::Choice(_) if value.starts_with("nort-") => lang.tr("Off", "Kapalı"),
                    Kind::Choice(options) => options
                        .iter()
                        .find(|option| option.0 == value)
                        .map_or(value, |option| option.1.get(lang)),
                    _ => value,
                };
                control.label(egui::RichText::new(shown).strong());
                control.label(
                    egui::RichText::new(lang.tr(
                        "Set by the selected build or profile",
                        "Seçili sürüm veya profil belirliyor",
                    ))
                    .color(theme::MUTED)
                    .small(),
                );
                return;
            }
            let ui = control;
            let mut new: Option<String> = None;
            match &it.kind {
                Kind::Toggle => {
                    let mut on = value == "1";
                    let text = if on {
                        lang.tr("On", "Açık")
                    } else {
                        lang.tr("Off", "Kapalı")
                    };
                    if ui.checkbox(&mut on, text).changed() {
                        new = Some(if on { "1" } else { "0" }.to_owned());
                    }
                }
                Kind::Choice(opts) => {
                    let shown = opts
                        .iter()
                        .find(|o| o.0 == value)
                        .map_or(value, |o| o.1.get(lang));
                    egui::ComboBox::from_id_salt(it.key)
                        .width(235.0)
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (v, name) in opts.iter() {
                                if ui.selectable_label(value == *v, name.get(lang)).clicked() {
                                    new = Some((*v).to_owned());
                                }
                            }
                        });
                }
                Kind::Number(_, hi, _) if value.parse::<f64>().is_err() => {
                    // Oyunun kendi değeri (bilinmiyor): önce bir değer seçtir.
                    if ui
                        .button(lang.tr("Set value", "Ayarla"))
                        .on_hover_text(lang.tr(
                            "Use a custom value for this setting",
                            "Bu ayara özel bir değer ver",
                        ))
                        .clicked()
                    {
                        new = Some(format!("{hi}"));
                    }
                }
                Kind::Number(lo, hi, step) => {
                    let mut x: f64 = value.parse().unwrap_or(*lo);
                    // The scene's size in pixels, and no scale past 4K.
                    let output = (key == env_keys::canonical("VICTORY_RENDER_SCALE"))
                        .then(|| {
                            let output = env_keys::canonical("VICTORY_OUTPUT");
                            let asked = saved
                                .overrides
                                .get(output)
                                .or_else(|| runtime.base.get(output))
                                .map(String::as_str)
                                .or_else(|| saved.profile.default_value(output, saved.runner))
                                .or_else(|| runtime.defaults.get(output).map(String::as_str))?;
                            supersample::output_size(asked)
                        })
                        .flatten();
                    let hi = &output.map_or(*hi, supersample::highest_scale);
                    x = x.min(*hi);
                    let mut slider = egui::Slider::new(&mut x, *lo..=*hi).step_by(*step);
                    if *step < 0.01 {
                        slider = slider.fixed_decimals(3);
                    }
                    let r = ui.add(slider);
                    if r.changed() {
                        new = Some(slider_value(x, *step));
                    }
                    if let Some(output) = output {
                        let (width, height) = supersample::scene_size(output, x);
                        ui.label(
                            egui::RichText::new(format!(
                                "{} {width}×{height}",
                                lang.tr("Scene:", "İç çözünürlük:")
                            ))
                            .color(theme::MUTED)
                            .small(),
                        );
                    }
                }
                Kind::Text => {
                    let mut s = value.to_owned();
                    if ui
                        .add(egui::TextEdit::singleline(&mut s).desired_width(160.0))
                        .changed()
                    {
                        new = Some(s);
                    }
                }
            }
            if let Some(v) = new {
                saved.overrides.insert(key.to_owned(), v);
            }
            if changed {
                ui.horizontal(|ui| {
                    if ui
                        .small_button(lang.tr("Reset", "Sıfırla"))
                        .on_hover_text(format!(
                            "{} {}",
                            lang.tr("Default value", "Varsayılan değer"),
                            if default == "oyunun" {
                                lang.tr("Game default", "Oyunun kendi değeri")
                            } else {
                                default
                            }
                        ))
                        .clicked()
                    {
                        saved.overrides.remove(key);
                    }
                    ui.label(
                        egui::RichText::new(lang.tr("Custom value", "Kişisel ayar"))
                            .color(theme::MUTED)
                            .small(),
                    );
                });
            }
        });
    }

    fn item_group<'a>(
        ui: &mut egui::Ui,
        saved: &mut Saved,
        runtime: &Runtime,
        items: impl IntoIterator<Item = &'a Item>,
    ) {
        theme::card().show(ui, |ui| {
            for (i, it) in items.into_iter().enumerate() {
                if i != 0 {
                    ui.separator();
                }
                Self::item_row(saved, runtime, it, ui);
            }
        });
    }

    fn shader_changed(&self) -> bool {
        self.experimental
            .iter()
            .filter(|i| i.recompiles)
            .any(|i| {
                let key = env_keys::canonical(i.key);
                self.saved.overrides.get(key) != self.saved_shader.get(key)
            })
    }

    fn keys_ui(&mut self, ui: &mut egui::Ui) {
        let lang = self.saved.language;
        ui.label(lang.tr("The game expects a controller, so each key here presses a controller button. Already set: WASD moves, the mouse or IJKL turns the camera, left click fires, right click aims, the wheel is the D-pad, and Z and C are the triggers (LT and RT).", "Oyun kumanda bekler, buradaki her tuş bir kumanda düğmesine basar. Hazır gelenler: WASD yürür, fare veya IJKL kamerayı çevirir, sol tık ateş eder, sağ tık nişan alır, tekerlek yön tuşlarıdır, Z ve C tetiklerdir (LT ve RT)."));
        ui.add_space(6.0);
        let mut remove = None;
        let names = self.names.clone();
        egui::Grid::new("keys")
            .num_columns(4)
            .striped(true)
            .show(ui, |ui| {
                ui.strong(lang.tr("Key", "Tuş"));
                ui.strong(lang.tr("Controller", "Kumanda"));
                ui.strong(lang.tr("Note", "Not"));
                ui.label("");
                ui.end_row();
                for (i, l) in self.keys.iter_mut().enumerate() {
                    let KeyLine::Bind { key, button, note } = l else {
                        continue;
                    };
                    egui::ComboBox::from_id_salt(("k", i))
                        .width(110.0)
                        .selected_text(key.as_str())
                        .show_ui(ui, |ui| {
                            for n in &names {
                                if ui.selectable_label(key == n, n).clicked() {
                                    *key = n.clone();
                                    self.keys_dirty = true;
                                }
                            }
                        });
                    egui::ComboBox::from_id_salt(("b", i))
                        .width(80.0)
                        .selected_text(button.as_str())
                        .show_ui(ui, |ui| {
                            for b in BUTTONS {
                                if ui.selectable_label(button == b, *b).clicked() {
                                    *button = (*b).to_owned();
                                    self.keys_dirty = true;
                                }
                            }
                        });
                    if ui
                        .add_sized([360.0, 20.0], egui::TextEdit::singleline(note))
                        .changed()
                    {
                        self.keys_dirty = true;
                    }
                    ui.horizontal(|ui| {
                        if ui.small_button(lang.tr("Remove", "Sil")).clicked() {
                            remove = Some(i);
                        }
                        if RESERVED.contains(&key.as_str()) {
                            ui.colored_label(
                                egui::Color32::from_rgb(255, 90, 90),
                                lang.tr("Conflicts with a movement key", "Hareket tuşuyla çakışır"),
                            );
                        }
                    });
                    ui.end_row();
                }
            });
        if let Some(i) = remove {
            self.keys.remove(i);
            self.keys_dirty = true;
        }
        if ui.button(lang.tr("+ Add binding", "+ Tuş ekle")).clicked() {
            self.keys.push(KeyLine::Bind {
                key: "T".to_owned(),
                button: "A".to_owned(),
                note: String::new(),
            });
            self.keys_dirty = true;
        }
    }

    fn advanced_ui(&mut self, ui: &mut egui::Ui) {
        let lang = self.saved.language;
        ui.label(lang.tr(
            "Add a setting by its name, for example KHYZRO_OUTPUT.",
            "Adını bildiğin bir ayarı ekle, örneğin KHYZRO_OUTPUT.",
        ));
        ui.horizontal(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.advanced_key)
                    .hint_text("KHYZRO_...")
                    .desired_width(280.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.advanced_value)
                    .hint_text(lang.tr("Value", "Değer"))
                    .desired_width(120.0),
            );
            if ui.button(lang.tr("Add", "Ekle")).clicked()
                && env_keys::is_setting(self.advanced_key.trim())
            {
                self.saved.overrides.insert(
                    env_keys::canonical(self.advanced_key.trim()).to_owned(),
                    self.advanced_value.trim().to_owned(),
                );
                self.advanced_key.clear();
                self.advanced_value.clear();
            }
        });
        ui.separator();
        ui.strong(lang.tr("Launch settings", "Oyun açılış ayarları"));
        let mut remove = None;
        let env = self.environment();
        egui::Grid::new("all")
            .num_columns(3)
            .striped(true)
            .show(ui, |ui| {
                for (k, v) in &env {
                    ui.monospace(k);
                    ui.monospace(v);
                    ui.horizontal(|ui| {
                        if self.saved.overrides.contains_key(k)
                            && ui.small_button(lang.tr("Remove", "Kaldır")).clicked()
                        {
                            remove = Some(k.clone());
                        }
                        if let Some(value) = self.saved.profile.fixed(k, self.saved.runner) {
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} {value}",
                                    lang.tr("Effective value", "Uygulanan değer")
                                ))
                                .small()
                                .color(theme::LILAC),
                            );
                        } else if env_keys::is_setting(k)
                            && k != env_keys::canonical("VICTORY_FIDELITYFX_DIR")
                            && !matches!(k.as_str(), "KHYZRO_LAUNCH_RUNNER" | "KHYZRO_LAUNCH_GPU_PROFILE")
                            && !self.runtime.passed.contains(k)
                        {
                            ui.colored_label(
                                egui::Color32::from_rgb(255, 90, 90),
                                lang.tr("Not forwarded", "Oyuna ulaşmaz"),
                            );
                        }
                    });
                    ui.end_row();
                }
            });
        if let Some(k) = remove {
            self.saved.overrides.remove(&k);
        }
        ui.separator();
        ui.label(format!(
            "{} · {}: {} · {}: {}",
            self.root.display(),
            lang.tr("Defaults", "Varsayılanlar"),
            self.runtime.defaults.len(),
            lang.tr("Settings sent to the game", "Oyuna gönderilen ayarlar"),
            self.runtime.passed.len()
        ));
    }
}

fn log_tail(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let offset = file.metadata()?.len().saturating_sub(8192);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(16384).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let text = if offset == 0 {
        &text
    } else {
        text.split_once('\n')
            .map_or(text.as_ref(), |(_, tail)| tail)
    };
    Ok(text.trim_end().to_owned())
}

impl App {
    fn start_warm(&mut self, mode: warm::Mode) {
        let lang = self.saved.language;
        self.tab = Tab::Cache;
        if self.warm.is_some() || self.game.is_some() || game_running() {
            self.warm_tone = theme::AMBER;
            self.warm_message = lang
                .tr(
                    "Close the game before preparing the cache.",
                    "Önbelleği hazırlamak için önce oyunu kapat.",
                )
                .to_owned();
            return;
        }
        let directory = match self.valid_game_directory() {
            Ok(directory) => directory,
            Err(message) => {
                self.warm_tone = theme::AMBER;
                self.warm_message = message;
                return;
            }
        };
        match self.session(directory).and_then(|session| warm::Job::start(&self.root, session, mode, lang)) {
            Ok(job) => {
                self.warm_log = Some(job.log_path().to_owned());
                self.warm_tail.clear();
                self.warm_updated = None;
                self.warm_message.clear();
                self.warm = Some(job);
            }
            Err(error) => {
                self.warm_tone = theme::AMBER;
                self.warm_message = format!(
                    "{} {error}",
                    lang.tr(
                        "Could not start cache warmup.",
                        "Önbellek hazırlığı başlatılamadı."
                    )
                );
            }
        }
    }

    fn refresh_jobs(&mut self, ctx: &egui::Context) {
        let lang = self.saved.language;
        if let Some(game) = self.game.as_mut() {
            ctx.request_repaint_after(Duration::from_secs(1));
            match game.try_wait() {
                Ok(Some(status)) => {
                    self.game = None;
                    self.status = if status.success() {
                        lang.tr("Game session ended.", "Oyun oturumu kapandı.")
                            .to_owned()
                    } else {
                        format!(
                            "{} ({status}).",
                            lang.tr("Game session ended", "Oyun oturumu sona erdi")
                        )
                    };
                }
                Err(error) => {
                    self.game = None;
                    self.status = format!(
                        "{} {error}",
                        lang.tr("Could not read the game status.", "Oyun durumu okunamadı.")
                    );
                }
                Ok(None) => {}
            }
        }
        if let Some(job) = self.warm.as_mut() {
            ctx.request_repaint_after(Duration::from_millis(400));
            let result = job.poll();
            let finished = !matches!(result, Ok(None));
            if (finished
                || self
                    .warm_updated
                    .is_none_or(|updated| updated.elapsed() >= Duration::from_secs(1)))
                && let Some(log) = &self.warm_log
            {
                self.warm_updated = Some(Instant::now());
                if let Ok(tail) = log_tail(log) {
                    self.warm_tail = tail;
                }
            }
            self.warm_tone = theme::MUTED;
            match result {
                Ok(None) => {}
                Ok(Some(completion)) => {
                    self.warm_tone = if completion.success {
                        theme::MINT
                    } else if completion.cancelled {
                        theme::MUTED
                    } else {
                        theme::AMBER
                    };
                    self.warm_message = completion.detail;
                    self.warm = None;
                }
                Err(error) => {
                    self.warm_tone = theme::AMBER;
                    self.warm_message = format!(
                        "{} {error}",
                        lang.tr(
                            "Cache warmup ended unexpectedly.",
                            "Önbellek hazırlığı kesildi."
                        )
                    );
                    self.warm = None;
                }
            }
        }
    }

    fn game_folder_ui(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let lang = self.saved.language;
        let folder = self.game_directory();
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width((ui.available_width() - 141.0).max(140.0));
                ui.label(
                    egui::RichText::new(lang.tr("Game folder", "Oyun klasörü"))
                        .color(theme::LILAC)
                        .small(),
                );
                if let Some(folder) = &folder {
                    ui.add(egui::Label::new(folder.display().to_string()).truncate())
                        .on_hover_text(folder.display().to_string());
                } else {
                    ui.label(
                        egui::RichText::new(lang.tr(
                            "Choose the folder containing the game executable.",
                            "Oyun dosyasının bulunduğu klasörü seç.",
                        ))
                        .color(theme::AMBER),
                    );
                }
            });
            if ui
                .add_enabled(
                    self.warm.is_none() && self.game.is_none(),
                    theme::button(lang.tr("Choose folder", "Klasör seç"), false),
                )
                .clicked()
                && let Some(path) = setup::pick_game_directory(
                    frame,
                    folder.as_deref(),
                    lang.tr("Select the game folder", "Oyun klasörünü seç"),
                )
            {
                self.status = match self.set_game_directory(&path) {
                    Ok(()) => {
                        self.warm_message.clear();
                        lang.tr("Game folder saved.", "Oyun klasörü kaydedildi.")
                            .to_owned()
                    }
                    Err(message) => message,
                };
            }
        });
    }

    fn profile_ui(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let lang = self.saved.language;
        theme::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(
                egui::RichText::new(lang.tr("Game profile", "Oyun profili"))
                    .size(21.0)
                    .strong(),
            );
            ui.add_space(3.0);
            ui.columns(2, |columns| {
                let [version, profile] = columns else {
                    unreachable!()
                };
                version.label(
                    egui::RichText::new(lang.tr("Game build", "Oyun sürümü"))
                        .color(theme::LILAC)
                        .small(),
                );
                egui::ComboBox::from_id_salt("runner")
                    .width(version.available_width())
                    .selected_text(self.saved.runner.label(lang))
                    .show_ui(version, |ui| {
                        for runner in Runner::ALL.into_iter().filter(|runner| runner.available(&self.root)) {
                            ui.selectable_value(&mut self.saved.runner, runner, runner.label(lang));
                        }
                    });
                if !self.saved.profile.supported_by(self.saved.runner) {
                    self.saved.profile = Profile::Default;
                }
                profile.label(
                    egui::RichText::new(lang.tr("Graphics profile", "Grafik profili"))
                        .color(theme::LILAC)
                        .small(),
                );
                egui::ComboBox::from_id_salt("profile")
                    .width(profile.available_width())
                    .selected_text(self.saved.profile.label(lang))
                    .show_ui(profile, |ui| {
                        for profile in Profile::ALL {
                            let eligible = profile.supported_by(self.saved.runner);
                            let response = ui.add_enabled(
                                eligible,
                                egui::Button::selectable(
                                    profile == self.saved.profile,
                                    profile.label(lang),
                                ),
                            );
                            if response
                                .on_disabled_hover_text(
                                    lang.tr(
                                        "Not available for the selected build.",
                                        "Seçili sürümde kullanılamaz.",
                                    ),
                                )
                                .clicked()
                            {
                                self.saved.profile = profile;
                            }
                        }
                    });
            });
            ui.label(egui::RichText::new(self.saved.profile.description(lang)).color(theme::MUTED));
            if let Some(warning) = self.saved.profile.warning(lang) {
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(warning)
                        .color(theme::AMBER)
                        .small(),
                );
            }
            ui.separator();
            self.game_folder_ui(ui, frame);
        });
    }

    fn warm_actions(&mut self, ui: &mut egui::Ui) {
        let lang = self.saved.language;
        let enabled = self.warm.is_none() && self.game.is_none();
        ui.columns(2, |columns| {
            let [cache, full] = columns else {
                unreachable!()
            };
            self.warm_card(
                cache,
                enabled,
                warm::Mode::Cache,
                lang.tr("Cache Warm", "Hızlı hazırlık"),
                lang.tr(
                    "Prepares the shaders from your earlier sessions. Run it after a graphics driver update.",
                    "Önceki oturumlarında kullanılan shader'ları hazırlar. Ekran kartı sürücüsünü güncelleyince çalıştır.",
                ),
            );
            self.warm_card(
                full,
                enabled,
                warm::Mode::Full,
                lang.tr("Full Warm", "Tam hazırlık"),
                lang.tr(
                    "Prepares every known shader. Best before the first session. Takes much longer.",
                    "Bilinen bütün shader'ları hazırlar. İlk oyundan önce önerilir. Çok daha uzun sürer.",
                ),
            );
        });
    }

    fn warm_card(
        &mut self,
        ui: &mut egui::Ui,
        enabled: bool,
        mode: warm::Mode,
        title: &str,
        description: &str,
    ) {
        theme::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(egui::RichText::new(title).size(19.0).strong());
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), 40.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_min_height(40.0);
                    ui.label(egui::RichText::new(description).color(theme::MUTED));
                },
            );
            if ui
                .add_enabled(
                    enabled,
                    theme::button(
                        self.saved.language.tr("Start", "Başlat"),
                        false,
                    ),
                )
                .clicked()
            {
                self.start_warm(mode);
            }
        });
    }

    fn cache_ui(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let lang = self.saved.language;
        theme::title(
            ui,
            lang.tr("Cache", "Önbellek"),
            &format!(
                "{} · {}",
                self.saved.runner.label(lang),
                lang.tr(
                    "Prepare shaders before playing to avoid stutter.",
                    "Takılmayı önlemek için shader'ları oynamadan önce hazırla."
                )
            ),
        );
        theme::card().show(ui, |ui| self.game_folder_ui(ui, frame));
        self.warm_actions(ui);
        ui.add_space(8.0);
        if self.warm.is_some() || !self.warm_message.is_empty() || self.warm_log.is_some() {
            theme::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    if let Some(job) = self.warm.as_mut() {
                        ui.add(egui::Spinner::new().color(theme::PINK));
                        let seconds = job.elapsed().as_secs();
                        ui.strong(format!(
                            "{} · {:02}:{:02}",
                            job.stage(lang),
                            seconds / 60,
                            seconds % 60
                        ));
                        if job.can_cancel()
                            && ui.small_button(lang.tr("Cancel", "İptal")).clicked()
                            && let Err(error) = job.cancel()
                        {
                            self.warm_message = format!(
                                "{} {error}",
                                lang.tr("Could not cancel warmup.", "İptal edilemedi.")
                            );
                        }
                    }
                    if let Some(path) = &self.warm_log
                        && ui.small_button(lang.tr("Open log", "Günlüğü aç")).clicked()
                        && let Err(error) =
                            std::process::Command::new("notepad.exe").arg(path).spawn()
                    {
                        self.warm_message = format!(
                            "{} {error}",
                            lang.tr("Could not open the log.", "Günlük açılamadı.")
                        );
                    }
                });
                if !self.warm_message.is_empty() {
                    ui.colored_label(self.warm_tone, &self.warm_message);
                }
                if !self.warm_tail.is_empty() {
                    egui::ScrollArea::vertical()
                        .id_salt("warm-result")
                        .max_height(160.0)
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(&self.warm_tail)
                                    .monospace()
                                    .small()
                                    .color(theme::MUTED),
                            );
                        });
                }
            });
            ui.add_space(8.0);
        }
        ui.label(egui::RichText::new(lang.tr("The graphics card has to prepare each shader once. Doing it here, before playing, prevents stutter in the game.", "Ekran kartı her shader'ı bir kez hazırlamak zorundadır. Bunu oynamadan önce burada yapmak oyundaki takılmaları önler.")).color(theme::MUTED));
        Self::item_group(ui, &mut self.saved, &self.runtime, CACHE_ITEMS);
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let lang = self.saved.language;
        self.refresh_jobs(ctx);
        if self.warm.is_some() && ctx.input(|input| input.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.tab = Tab::Cache;
            self.warm_message = lang
                .tr(
                    "Wait for the cache warmup to finish before closing the launcher.",
                    "Başlatıcıyı kapatmak için önbellek hazırlığının bitmesini bekle.",
                )
                .to_owned();
        }
        egui::SidePanel::left("navigation")
            .exact_width(196.0)
            .resizable(false)
            .frame(theme::panel(theme::RAIL, 16, 23).stroke(egui::Stroke::new(1.0, theme::BORDER)))
            .show(ctx, |ui| {
                ui.label(
                    egui::RichText::new(theme::APP_NAME)
                        .size(19.0)
                        .strong()
                        .color(theme::PINK),
                );
                ui.add_space(15.0);
                for tab in Tab::ALL {
                    if theme::navigation(ui, tab.label(lang), self.tab == tab).clicked() {
                        self.tab = tab;
                    }
                }
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.label(
                        egui::RichText::new("Xbox Series X")
                            .color(theme::MUTED)
                            .small(),
                    );
                    ui.add_space(5.0);
                    ui.horizontal(|ui| {
                        for language in Language::ALL {
                            if ui
                                .selectable_label(lang == language, language.name())
                                .clicked()
                            {
                                self.change_language(language);
                            }
                        }
                    });
                });
            });
        egui::TopBottomPanel::bottom("actions").frame(theme::panel(theme::RAIL, 24, 14))
            .show(ctx, |ui| {
                for warning in self.conflicts() {
                    ui.colored_label(theme::AMBER, warning);
                }
                if self.shader_changed() {
                    ui.colored_label(theme::AMBER, lang.tr("Shader settings changed. Run Cache Warm on the Cache page to avoid stutter in the next session.", "Shader ayarları değişti. Sonraki oturumda takılmamak için Önbellek sayfasından Hızlı hazırlık'ı çalıştır."));
                }
                ui.horizontal(|ui| {
                    let status = if self.warm.is_some() { lang.tr("Preparing cache", "Önbellek hazırlanıyor") }
                        else if !self.status.is_empty() { &self.status }
                        else if self.game_directory().is_none() { lang.tr("Select the game folder first.", "Önce oyun klasörünü seç.") }
                        else if self.dirty() { lang.tr("Unsaved changes", "Kaydedilmemiş ayarlar") }
                        else { lang.tr("Ready to launch", "Başlatmaya hazır") };
                    let tone = if self.dirty() { theme::AMBER } else if self.status.is_empty() && self.warm.is_none() { theme::MINT } else { theme::LILAC };
                    let status_width = (ui.available_width() - 270.0).max(110.0);
                    ui.add_sized([status_width, 35.0], egui::Label::new(egui::RichText::new(status).color(tone)).truncate())
                        .on_hover_text(status);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let enabled = self.game.is_none() && self.warm.is_none();
                        if ui.add_enabled(enabled, theme::button(lang.tr("Launch game", "Oyunu başlat"), true).min_size(egui::vec2(152.0, 38.0))).clicked() {
                            self.launch();
                        }
                        if ui.add_enabled(self.dirty(), theme::button(lang.tr("Save", "Kaydet"), false)).clicked() && let Err(error) = self.save() {
                            self.status = format!("{} {error}", lang.tr("Could not save settings.", "Ayarlar kaydedilemedi."));
                        }
                    });
                });
            });
        egui::CentralPanel::default().frame(theme::panel(theme::BG, 24, 20)).show(ctx, |ui| {
            egui::ScrollArea::vertical().id_salt(self.tab as u8).auto_shrink([false, false]).show(ui, |ui| {
                match self.tab {
                    Tab::Home => {
                        theme::hero(ui, self.art.as_ref());
                        ui.add_space(9.0);
                        self.profile_ui(ui, frame);
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.heading(lang.tr("Cache", "Önbellek"));
                            if self.warm.is_some() && ui.button(lang.tr("View progress", "İlerlemeyi gör")).clicked() {
                                self.tab = Tab::Cache;
                            }
                        });
                        self.warm_actions(ui);
                    }
                    Tab::Display => {
                        theme::title(ui, lang.tr("Display", "Görüntü"), lang.tr("Resolution, FSR, lighting and detail. Changes apply the next time the game starts.", "Çözünürlük, FSR, ışık ve detay. Değişiklikler oyun yeniden açılınca geçerli olur."));
                        self.profile_ui(ui, frame);
                        ui.add_space(8.0);
                        for (title, keys) in DISPLAY_SECTIONS {
                            ui.heading(title.get(lang));
                            let items = self.display.iter().filter(|item| keys.contains(&item.key));
                            Self::item_group(ui, &mut self.saved, &self.runtime, items);
                            ui.add_space(8.0);
                        }
                        if self.saved.runner == Runner::Player
                            && matches!(self.saved.profile, Profile::Default | Profile::Native1440p60)
                        {
                            ui.heading(lang.tr("Night lighting", "Gece ışığı"));
                            Self::item_group(ui, &mut self.saved, &self.runtime, SKY_FILL_ITEMS);
                            ui.add_space(8.0);
                        }
                        if self.saved.profile == Profile::Native1440p60 {
                            ui.heading(lang.tr("Performance profile", "Performans profili"));
                            Self::item_group(ui, &mut self.saved, &self.runtime, NATIVE60_ITEMS);
                        }
                    }
                    Tab::Controls => {
                        theme::title(ui, lang.tr("Controls", "Kontroller"), lang.tr("Mouse, in-game menu and keyboard bindings.", "Fare, oyun içi menü ve tuş atamaları."));
                        Self::item_group(ui, &mut self.saved, &self.runtime, &self.hud);
                        ui.add_space(8.0);
                        theme::card().show(ui, |ui| {
                            ui.heading(lang.tr("Keyboard bindings", "Tuş atamaları"));
                            self.keys_ui(ui);
                        });
                    }
                    Tab::Cache => self.cache_ui(ui, frame),
                    Tab::Experimental => {
                        theme::title(ui, lang.tr("Experimental", "Deneysel"), lang.tr("Technical performance settings. The defaults are the best values we know, so change them only to test or to work around a problem.", "Teknik performans ayarları. Varsayılanlar bildiğimiz en iyi değerlerdir, yalnız denemek veya bir sorunu aşmak için değiştir."));
                        Self::item_group(ui, &mut self.saved, &self.runtime, &self.experimental);
                    }
                    Tab::Advanced => {
                        theme::title(ui, lang.tr("Advanced", "Gelişmiş"), lang.tr("Every setting sent to the game at launch. Most players never need this page.", "Açılışta oyuna gönderilen bütün ayarlar. Çoğu oyuncunun bu sayfaya ihtiyacı olmaz."));
                        self.advanced_ui(ui);
                        if ui.button(lang.tr("Reset custom settings", "Kişisel ayarları sıfırla")).on_hover_text(lang.tr("Restore the default build, profile and preferences while keeping your keyboard bindings.", "Tuş haritasını koruyarak sürüm, profil ve görüntü seçeneklerini varsayılana döndürür.")).clicked() {
                            self.saved = Saved { language: lang, game_directory: self.saved.game_directory.clone(), ..Saved::default() };
                        }
                    }
                }
            });
        });
    }
}

/// `--dene <dosya>`: arayüz açmadan okunan varsayılanları, geçirilen adları ve
/// oyuna gidecek ortamı dosyaya yazar (sınama için).
fn dry_run(out: &Path) {
    let app = App::new(None);
    let mut text = format!(
        "kök: {}\nsürüm: {} ({})\nprofil: {}\n\nvarsayılanlar:\n",
        app.root.display(),
        app.saved.runner.id(),
        app.saved.runner.path(&app.root).display(),
        app.saved.profile.id()
    );
    for (key, value) in &app.runtime.defaults {
        text.push_str(&format!("  {key} = {value}\n"));
    }
    text.push_str("\neffective graphics settings:\n");
    for key in [
        "VICTORY_RT_PRESET",
        "VICTORY_BVH_BUILDER",
        "VICTORY_OUTPUT",
        "VICTORY_RENDER_SCALE",
        "VICTORY_FSR_FRAMEGEN",
        "VICTORY_DLSS_FRAMEGEN",
        "VICTORY_LOD_SCALE",
        "VICTORY_SMALL_CULL",
        "VICTORY_VEHICLE_LOD_BIAS",
    ] {
        let value = app.effective(key);
        if !value.is_empty() {
            text.push_str(&format!("  {} = {value}\n", env_keys::canonical(key)));
        }
    }
    text.push_str(&format!(
        "\nyerel ayarlar: {:?}\n",
        app.runtime.base
    ));
    text.push_str(&format!(
        "\ngeçirilen adlar: {}\n",
        app.runtime.passed.len()
    ));
    let missing: Vec<_> = app
        .display
        .iter()
        .chain(&app.hud)
        .chain(&app.experimental)
        .chain(CACHE_ITEMS)
        .chain(NATIVE60_ITEMS)
        .chain(SKY_FILL_ITEMS)
        .map(|item| item.key)
        .filter(|key| !app.runtime.passed.contains(env_keys::canonical(key)))
        .collect();
    text.push_str(&format!(
        "menüde olup oyuna ulaşmayan: {missing:?}\n\nkayıtlı değişiklikler: {:?}\n",
        app.saved.overrides
    ));
    text.push_str("\naçılış ortamı:\n");
    if let Ok(directory) = app.valid_game_directory()
        && let Ok(session) = app.session(directory)
    {
        for (key, value) in session.environment {
            text.push_str(&format!("  {key} = {}\n", value.to_string_lossy()));
        }
    }
    let binds = app
        .keys
        .iter()
        .filter(|key| matches!(key, KeyLine::Bind { .. }))
        .count();
    text.push_str(&format!(
        "tuslar.txt: {} satır, {binds} tuş\n",
        app.keys.len()
    ));
    let _ = std::fs::write(out, text);
}

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();
    if args.len() >= 2 && args[1] == "--baslat" {
        App::new(None).launch();
        return Ok(());
    }
    if args.len() >= 3 && args[1] == "--dene" {
        dry_run(Path::new(&args[2]));
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1120.0, 800.0])
            .with_min_inner_size([900.0, 665.0])
            .with_title(theme::APP_NAME)
            .with_icon(theme::app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        theme::APP_NAME,
        options,
        Box::new(|cc| Ok(Box::new(App::new(theme::install(&cc.egui_ctx))))),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        DISPLAY_SECTIONS, Profile, Runner, Saved, display_items, experimental_items, hud_items, slider_value,
    };
    use crate::env_keys;
    use crate::launch_defaults::FORWARDED;

    #[test]
    fn every_setting_is_shown_once_explained_and_sent() {
        let display = display_items();
        for item in &display {
            let places = DISPLAY_SECTIONS.iter().flat_map(|section| section.1).filter(|key| **key == item.key).count();
            assert_eq!(places, 1, "{}", item.key);
        }
        for item in display.iter().chain(&hud_items()).chain(&experimental_items()) {
            assert!(!item.help.0.is_empty() && !item.help.1.is_empty(), "{}", item.key);
            assert!(
                FORWARDED.iter().any(|key| env_keys::canonical(key) == env_keys::canonical(item.key)),
                "{} does not reach the game",
                item.key
            );
        }
    }

    #[test]
    fn sky_fill_slider_keeps_sub_cent_increments_and_zero() {
        assert_eq!(slider_value(0.055, 0.005), "0.055");
        assert_eq!(slider_value(0.005, 0.005), "0.005");
        assert_eq!(slider_value(0.0, 0.005), "0");
    }

    #[test]
    fn fresh_and_legacy_settings_choose_their_expected_profiles() {
        let fresh = Saved::default();
        assert_eq!(fresh.runner, Runner::Player);
        assert_eq!(fresh.profile, Profile::Default);

        let legacy: Saved =
            serde_json::from_str(r#"{"runner":"WaterCandidate","overrides":{}}"#).unwrap();
        assert_eq!(legacy.runner, Runner::WaterCandidate);
        assert_eq!(legacy.profile, Profile::Default);

        let explicit: Saved =
            serde_json::from_str(r#"{"runner":"Player","profile":"Default"}"#).unwrap();
        assert_eq!(explicit.runner, Runner::Player);
        assert_eq!(explicit.profile, Profile::Default);

        let legacy_native: Saved =
            serde_json::from_str(r#"{"runner":"Player","profile":"Native1440p60"}"#).unwrap();
        assert_eq!(legacy_native.profile, Profile::Native1440p60);

        let alias_experimental: Saved = serde_json::from_str(
            r#"{"runner":"Player","profile":"PerformanceExperimental"}"#,
        )
        .unwrap();
        assert_eq!(alias_experimental.profile, Profile::Native1440p60);
    }
}
