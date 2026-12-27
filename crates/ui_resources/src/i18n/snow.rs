use gpui::SharedString;

use super::{Lang, active};

pub struct SnowStrings {
    pub show: SharedString,
    pub hide: SharedString,
}

pub fn snow_strings() -> &'static SnowStrings {
    match active() {
        Lang::En => &EN,
        Lang::Es => &ES,
        Lang::Zh => &ZH,
        Lang::Pt => &PT,
        Lang::Ru => &RU,
        Lang::Ja => &JA,
        Lang::De => &DE,
        Lang::Fr => &FR,
        Lang::Ko => &KO,
        Lang::It => &IT,
        Lang::Tr => &TR,
        Lang::Pl => &PL,
        Lang::Nl => &NL,
        Lang::Uk => &UK,
        Lang::Vi => &VI,
        Lang::Id => &ID,
        Lang::Th => &TH,
        Lang::Cs => &CS,
        Lang::Sv => &SV,
        Lang::Hi => &HI,
    }
}

static EN: SnowStrings = SnowStrings {
    show: SharedString::new_static("Show snow"),
    hide: SharedString::new_static("Hide snow"),
};

static ES: SnowStrings = SnowStrings {
    show: SharedString::new_static("Mostrar nieve"),
    hide: SharedString::new_static("Ocultar nieve"),
};

static ZH: SnowStrings = SnowStrings {
    show: SharedString::new_static("显示雪花"),
    hide: SharedString::new_static("隐藏雪花"),
};

static PT: SnowStrings = SnowStrings {
    show: SharedString::new_static("Mostrar neve"),
    hide: SharedString::new_static("Ocultar neve"),
};

static RU: SnowStrings = SnowStrings {
    show: SharedString::new_static("Показать снег"),
    hide: SharedString::new_static("Скрыть снег"),
};

static JA: SnowStrings = SnowStrings {
    show: SharedString::new_static("雪を表示"),
    hide: SharedString::new_static("雪を非表示"),
};

static DE: SnowStrings = SnowStrings {
    show: SharedString::new_static("Schnee anzeigen"),
    hide: SharedString::new_static("Schnee ausblenden"),
};

static FR: SnowStrings = SnowStrings {
    show: SharedString::new_static("Afficher la neige"),
    hide: SharedString::new_static("Masquer la neige"),
};

static KO: SnowStrings = SnowStrings {
    show: SharedString::new_static("눈 표시"),
    hide: SharedString::new_static("눈 숨기기"),
};

static IT: SnowStrings = SnowStrings {
    show: SharedString::new_static("Mostra la neve"),
    hide: SharedString::new_static("Nascondi la neve"),
};

static TR: SnowStrings = SnowStrings {
    show: SharedString::new_static("Karı göster"),
    hide: SharedString::new_static("Karı gizle"),
};

static PL: SnowStrings = SnowStrings {
    show: SharedString::new_static("Pokaż śnieg"),
    hide: SharedString::new_static("Ukryj śnieg"),
};

static NL: SnowStrings = SnowStrings {
    show: SharedString::new_static("Sneeuw tonen"),
    hide: SharedString::new_static("Sneeuw verbergen"),
};

static UK: SnowStrings = SnowStrings {
    show: SharedString::new_static("Показати сніг"),
    hide: SharedString::new_static("Сховати сніг"),
};

static VI: SnowStrings = SnowStrings {
    show: SharedString::new_static("Hiện tuyết rơi"),
    hide: SharedString::new_static("Ẩn tuyết rơi"),
};

static ID: SnowStrings = SnowStrings {
    show: SharedString::new_static("Tampilkan salju"),
    hide: SharedString::new_static("Sembunyikan salju"),
};

static TH: SnowStrings = SnowStrings {
    show: SharedString::new_static("แสดงหิมะ"),
    hide: SharedString::new_static("ซ่อนหิมะ"),
};

static CS: SnowStrings = SnowStrings {
    show: SharedString::new_static("Zobrazit sníh"),
    hide: SharedString::new_static("Skrýt sníh"),
};

static SV: SnowStrings = SnowStrings {
    show: SharedString::new_static("Visa snö"),
    hide: SharedString::new_static("Dölj snö"),
};

static HI: SnowStrings = SnowStrings {
    show: SharedString::new_static("बर्फ़ दिखाएँ"),
    hide: SharedString::new_static("बर्फ़ छिपाएँ"),
};
