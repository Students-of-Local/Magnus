// Code lookup entry points, not authority for currency or applicability.
// Cross-checked 2026-12-19 against the state law library and jurisdiction guides.
// https://guides.sll.texas.gov/texas-law/other-states
// https://www.cookcountyil.gov/state-and-territorial-statutes-and-constitutions
// https://guides.loc.gov/federal-statutes/united-states-code
// AR, GA, MS and TN link from government pages to publisher-hosted codes.
// IN opens the current code navigator at Title 1. NY and PA include unconsolidated laws.
#[rustfmt::skip]
pub(super) const SITES: &[(&str, &str, &str)] = &[
    ("al", "Alabama", "https://alison.legislature.state.al.us/code-of-alabama"),
    ("ak", "Alaska", "https://www.akleg.gov/basis/statutes.asp"),
    ("az", "Arizona", "https://www.azleg.gov/arstitle/"),
    ("ar", "Arkansas", "https://www.arkleg.state.ar.us/ArkansasLaw"),
    ("ca", "California", "https://leginfo.legislature.ca.gov/faces/codes.xhtml"),
    ("co", "Colorado", "https://leg.colorado.gov/agencies/office-legislative-legal-services/colorado-revised-statutes"),
    ("ct", "Connecticut", "https://www.cga.ct.gov/current/pub/titles.htm"),
    ("de", "Delaware", "https://delcode.delaware.gov/"),
    ("dc", "District of Columbia", "https://code.dccouncil.gov/us/dc/council/code"),
    ("fl", "Florida", "https://www.leg.state.fl.us/statutes/"),
    ("ga", "Georgia", "https://law.georgia.gov/legal-resources"),
    ("hi", "Hawaii", "https://www.capitol.hawaii.gov/hrsall/"),
    ("id", "Idaho", "https://legislature.idaho.gov/statutesrules/idstat/"),
    ("il", "Illinois", "https://www.ilga.gov/Legislation/ILCS/Chapters"),
    ("in", "Indiana", "https://iga.in.gov/laws/current/ic/titles/1"),
    ("ia", "Iowa", "https://www.legis.iowa.gov/law/iowaCode"),
    ("ks", "Kansas", "https://www.kslegislature.gov/laws/search/"),
    ("ky", "Kentucky", "https://apps.legislature.ky.gov/law/statutes/"),
    ("la", "Louisiana", "https://legis.la.gov/legis/LawSearch.aspx"),
    ("me", "Maine", "https://legislature.maine.gov/statutes/"),
    ("md", "Maryland", "https://mgaleg.maryland.gov/mgawebsite/Laws/Statutes"),
    ("ma", "Massachusetts", "https://malegislature.gov/Laws/GeneralLaws"),
    ("mi", "Michigan", "https://www.legislature.mi.gov/Laws/ChapterIndex"),
    ("mn", "Minnesota", "https://www.revisor.mn.gov/statutes/"),
    ("ms", "Mississippi", "https://www.sos.ms.gov/publications-external-affairs/mississippi-law"),
    ("mo", "Missouri", "https://revisor.mo.gov/main/Home.aspx"),
    ("mt", "Montana", "https://www.legmt.gov/statute/"),
    ("ne", "Nebraska", "https://nebraskalegislature.gov/laws/browse-statutes.php"),
    ("nv", "Nevada", "https://www.leg.state.nv.us/NRS/"),
    ("nh", "New Hampshire", "https://www.gencourt.state.nh.us/rsa/html/nhtoc.htm"),
    ("nj", "New Jersey", "https://lis.njleg.state.nj.us/nxt/gateway.dll?f=templates&fn=default.htm&vid=Publish:10.1048/Enu"),
    // NMOneSource is the state Compilation Commission's public database.
    // https://www.nmcompcomm.us/ and https://guides.loc.gov/law-us-new-mexico/legislative
    ("nm", "New Mexico", "https://nmonesource.com/nmos/nmsa/en/nav_date.do"),
    ("ny", "New York", "https://www.nysenate.gov/legislation/laws"),
    ("nc", "North Carolina", "https://www.ncleg.gov/Laws/GeneralStatutes/Index/"),
    ("nd", "North Dakota", "https://ndlegis.gov/general-information/north-dakota-century-code"),
    ("oh", "Ohio", "https://codes.ohio.gov/ohio-revised-code"),
    ("ok", "Oklahoma", "https://www.oklegislature.gov/osStatuesTitle.aspx"),
    ("or", "Oregon", "https://www.oregonlegislature.gov/bills_laws/Pages/ORS.aspx"),
    ("pa", "Pennsylvania", "https://www.palegis.us/statutes"),
    ("ri", "Rhode Island", "https://webserver.rilegislature.gov/Statutes/"),
    ("sc", "South Carolina", "https://www.scstatehouse.gov/code/statmast.php"),
    ("sd", "South Dakota", "https://sdlegislature.gov/statutes"),
    ("tn", "Tennessee", "https://wapp.capitol.tn.gov/apps/Information/About/Links"),
    ("tx", "Texas", "https://statutes.capitol.texas.gov/"),
    ("ut", "Utah", "https://le.utah.gov/xcode/code.html"),
    ("vt", "Vermont", "https://legislature.vermont.gov/statutes/"),
    ("va", "Virginia", "https://law.lis.virginia.gov/vacode/"),
    ("wa", "Washington", "https://app.leg.wa.gov/RCW/"),
    ("wv", "West Virginia", "https://code.wvlegislature.gov/"),
    ("wi", "Wisconsin", "https://docs.legis.wisconsin.gov/statutes/statutes"),
    ("wy", "Wyoming", "https://www.wyoleg.gov/stateStatutes/StateStatutes"),
    ("us", "United States", "https://uscode.house.gov/"),
];
