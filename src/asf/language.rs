//! The names of languages. ASF has them as on the web, such as `en-us`.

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
pub(super) fn code(name: &str) -> Option<String> {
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
}
