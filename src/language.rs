//! The names of languages. ASF has them as on the web, such as `en-us`, and OGM often
//! in English.

/// The codes of ISO 639-1 with two letters, each followed by that of ISO 639-2.
const CODES: &str = "\
    aaaar ababk aeave afafr akaka amamh anarg arara asasm avava ayaym azaze babak bebel \
    bgbul bhbih bibis bmbam bnben botib brbre bsbos cacat ceche chcha cocos crcre cscze \
    cuchu cvchv cywel dadan deger dvdiv dzdzo eeewe elgre eneng eoepo esspa etest eubaq \
    faper ffful fifin fjfij fofao frfre fyfry gagle gdgla glglg gngrn guguj gvglv hahau \
    heheb hihin hohmo hrhrv hthat huhun hyarm hzher iaina idind ieile igibo iiiii ikipk \
    ioido isice itita iuiku iwheb jajpn jvjav kageo kgkon kikik kjkua kkkaz klkal kmkhm \
    knkan kokor krkau kskas kukur kvkom kwcor kykir lalat lbltz lglug lilim lnlin lolao \
    ltlit lulub lvlav mgmlg mhmah mimao mkmac mlmal mnmon mrmar msmay mtmlt mybur nanau \
    nbnob ndnde nenep ngndo nldut nnnno nonor nrnbl nvnav nynya ococi ojoji omorm orori \
    ososs papan pipli plpol pspus ptpor quque rmroh rnrun rorum rurus rwkin sasan scsrd \
    sdsnd sesme sgsag sisin skslo slslv smsmo snsna sosom sqalb srsrp ssssw stsot susun \
    svswe swswa tatam tetel tgtgk ththa titir tktuk tltgl tntsn toton trtur tstso tttat \
    twtwi tytah uguig ukukr ururd uzuzb veven vivie vovol wawln wowol xhxho yiyid yoyor \
    zazha zhchi zuzul";

/// The code of ISO 639-2 for a language, such as `eng`.
pub(crate) fn code(name: &str) -> Option<String> {
    let language = name.split(['-', '_']).next()?.to_ascii_lowercase();
    if !language.bytes().all(|letter| letter.is_ascii_lowercase()) {
        return None;
    }
    match language.len() {
        2 => {
            let mut codes = CODES.split(' ');
            let found = codes.find_map(|code| code.strip_prefix(&language[..]));
            found.map(str::to_owned)
        }
        3 => Some(language),
        _ => None,
    }
}

/// English names, each followed by the code of ISO 639-2.
const NAMES: &str = "\
    albanian alb arabic ara basque baq bosnian bos bulgarian bul catalan cat chinese chi \
    croatian hrv czech cze danish dan dutch dut english eng estonian est finnish fin \
    french fre galician glg german ger greek gre hebrew heb hindi hin hungarian hun \
    icelandic ice indonesian ind irish gle italian ita japanese jpn korean kor latin lat \
    latvian lav lithuanian lit macedonian mac malay may norwegian nor persian per \
    polish pol portuguese por romanian rum russian rus serbian srp slovak slo \
    slovenian slv spanish spa swedish swe tamil tam telugu tel thai tha turkish tur \
    ukrainian ukr urdu urd vietnamese vie welsh wel";

/// The code of ISO 639-2 for a language that is written in some way, such as
/// `English`, `English [eng]` or `en-us`.
pub(crate) fn find(text: &str) -> Option<String> {
    let text = text.trim();
    let inside = text
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'));
    if let Some(code) = inside.and_then(|(name, _)| code(name.trim())) {
        return Some(code);
    }
    let name = text.split([' ', '[', '(']).next()?.to_ascii_lowercase();
    let mut names = NAMES.split(' ');
    while let (Some(known), Some(code)) = (names.next(), names.next()) {
        if known == name {
            return Some(code.to_owned());
        }
    }
    code(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages() {
        assert!(CODES.split(' ').all(|code| code.len() == 5));
        assert_eq!(code("en-us").as_deref(), Some("eng"));
        assert_eq!(code("PT").as_deref(), Some("por"));
        assert_eq!(code("fil-PH").as_deref(), Some("fil"));
        assert_eq!(code("xx"), None);
        assert_eq!(code(""), None);
    }

    #[test]
    fn names() {
        assert_eq!(find("English").as_deref(), Some("eng"));
        assert_eq!(find("Portuguese (Brazil)").as_deref(), Some("por"));
        assert_eq!(find("Deutsch [ger]").as_deref(), Some("ger"));
        assert_eq!(find("pt_BR").as_deref(), Some("por"));
        assert_eq!(find("Moonforge"), None);
        assert_eq!(NAMES.split(' ').count() % 2, 0);
    }
}
