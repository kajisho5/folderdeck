//! .pptx を自前で組み立てる（PowerPoint が入っていなくても作れる）。
//!
//! 画像や動画は処理したそばから書き込むので、枚数が多くてもメモリを食わない。

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

use crate::convert::Prepared;
use crate::settings::{Aspect, Background, Fit};

const NS: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;
const REL_LAYOUT: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideLayout";
const REL_IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_VIDEO: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/video";
const REL_MEDIA: &str = "http://schemas.microsoft.com/office/2007/relationships/media";
const XML_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n";

/// レイアウトの番号（slideLayout1〜3）
const LAYOUT_TITLE: usize = 1;
const LAYOUT_SECTION: usize = 2;
const LAYOUT_BLANK: usize = 3;

pub fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            // XML に入れられない制御文字は落とす
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {}
            '\u{FFFE}' | '\u{FFFF}' => {}
            c => o.push(c),
        }
    }
    o
}

pub struct PptxWriter {
    zip: ZipWriter<BufWriter<File>>,
    slide_w: i64,
    slide_h: i64,
    fit: Fit,
    bg: Background,
    slides: Vec<(String, String)>,
    /// 表紙・区切りを除いた、画像・動画のスライドの枚数
    content: usize,
    media_count: usize,
    /// 拡張子 → Content-Type
    defaults: BTreeMap<&'static str, &'static str>,
}

/// スライド上の置き方（EMU）と、画像の切り抜き（向きを起こした後の見た目の座標で、割合）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub x: i64,
    pub y: i64,
    pub cx: i64,
    pub cy: i64,
    /// 左・上・右・下を切る割合（0.0〜1.0）
    pub crop: [f64; 4],
}

/// 縦横比を変えずに、上下左右の真ん中に置く。
pub fn place(slide_w: i64, slide_h: i64, img_w: u32, img_h: u32, fit: Fit) -> Placement {
    let (iw, ih) = (img_w.max(1) as f64, img_h.max(1) as f64);
    let (sw, sh) = (slide_w as f64, slide_h as f64);
    match fit {
        Fit::Contain => {
            let s = (sw / iw).min(sh / ih);
            let (cx, cy) = ((iw * s).round() as i64, (ih * s).round() as i64);
            Placement { x: (slide_w - cx) / 2, y: (slide_h - cy) / 2, cx, cy, crop: [0.0; 4] }
        }
        Fit::Cover => {
            let s = (sw / iw).max(sh / ih);
            let over_x = ((iw * s - sw) / (iw * s)).max(0.0) / 2.0;
            let over_y = ((ih * s - sh) / (ih * s)).max(0.0) / 2.0;
            Placement { x: 0, y: 0, cx: slide_w, cy: slide_h, crop: [over_x, over_y, over_x, over_y] }
        }
    }
}

/// EXIF の向き → パワポの回転（60000分の1度）と左右反転
fn orientation_xfrm(o: u8) -> (i64, bool, bool) {
    match o {
        2 => (0, true, false),
        3 => (10_800_000, false, false),
        4 => (0, false, true),
        5 => (16_200_000, true, false),
        6 => (5_400_000, false, false),
        7 => (5_400_000, true, false),
        8 => (16_200_000, false, false),
        _ => (0, false, false),
    }
}

/// 見た目の座標（中心0、-0.5〜0.5）の点を、元の画像の座標に戻す
fn to_source(o: u8, x: f64, y: f64) -> (f64, f64) {
    // 見た目 = D(元)。ここでは D の逆を計算する。
    match o {
        2 => (-x, y),
        3 => (-x, -y),
        4 => (x, -y),
        5 => (y, x),
        6 => (y, -x),   // D: (x,y)→(-y,x) の逆
        7 => (-y, -x),
        8 => (-y, x),   // D: (x,y)→(y,-x) の逆
        _ => (x, y),
    }
}

fn src_rect(o: u8, crop: [f64; 4]) -> Option<String> {
    if crop.iter().all(|c| *c <= 0.0) {
        return None;
    }
    let [l, t, r, b] = crop;
    let corners = [(l - 0.5, t - 0.5), (0.5 - r, t - 0.5), (l - 0.5, 0.5 - b), (0.5 - r, 0.5 - b)];
    let pts: Vec<(f64, f64)> = corners.iter().map(|&(x, y)| to_source(o, x, y)).collect();
    let min_x = pts.iter().map(|p| p.0).fold(f64::MAX, f64::min);
    let max_x = pts.iter().map(|p| p.0).fold(f64::MIN, f64::max);
    let min_y = pts.iter().map(|p| p.1).fold(f64::MAX, f64::min);
    let max_y = pts.iter().map(|p| p.1).fold(f64::MIN, f64::max);
    let pct = |v: f64| (v * 100_000.0).round() as i64;
    Some(format!(
        r#"<a:srcRect l="{}" t="{}" r="{}" b="{}"/>"#,
        pct(min_x + 0.5),
        pct(min_y + 0.5),
        pct(0.5 - max_x),
        pct(0.5 - max_y)
    ))
}

fn xfrm(p: &Placement, orientation: u8) -> String {
    let (rot, flip_h, flip_v) = orientation_xfrm(orientation);
    // 90度・270度回す場合、回す前の枠は縦横が入れ替わる。中心は同じ場所に置く。
    let (cx, cy) = if rot == 5_400_000 || rot == 16_200_000 { (p.cy, p.cx) } else { (p.cx, p.cy) };
    let x = p.x + (p.cx - cx) / 2;
    let y = p.y + (p.cy - cy) / 2;
    let mut attrs = String::new();
    if rot != 0 {
        attrs.push_str(&format!(r#" rot="{rot}""#));
    }
    if flip_h {
        attrs.push_str(r#" flipH="1""#);
    }
    if flip_v {
        attrs.push_str(r#" flipV="1""#);
    }
    format!(r#"<a:xfrm{attrs}><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>"#)
}

const SP_TREE_HEAD: &str = r#"<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#;

fn rels(items: &[(&str, &str, &str)]) -> String {
    let mut s = format!(r#"{XML_HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
    for (id, typ, target) in items {
        s.push_str(&format!(r#"<Relationship Id="{id}" Type="{typ}" Target="{target}"/>"#));
    }
    s.push_str("</Relationships>");
    s
}

impl PptxWriter {
    pub fn create(path: &Path, aspect: Aspect, fit: Fit, bg: Background) -> std::io::Result<PptxWriter> {
        let file = File::create(path)?;
        let (slide_w, slide_h) = match aspect {
            Aspect::Wide => (12_192_000, 6_858_000),
            Aspect::Standard => (9_144_000, 6_858_000),
        };
        let mut defaults = BTreeMap::new();
        defaults.insert("rels", "application/vnd.openxmlformats-package.relationships+xml");
        defaults.insert("xml", "application/xml");
        Ok(PptxWriter {
            zip: ZipWriter::new(BufWriter::with_capacity(1 << 20, file)),
            slide_w,
            slide_h,
            fit,
            bg,
            slides: Vec::new(),
            content: 0,
            media_count: 0,
            defaults,
        })
    }

    pub fn slide_count(&self) -> usize {
        self.slides.len()
    }

    pub fn content_count(&self) -> usize {
        self.content
    }

    fn opts(compress: bool, large: bool) -> SimpleFileOptions {
        SimpleFileOptions::default()
            .compression_method(if compress { CompressionMethod::Deflated } else { CompressionMethod::Stored })
            .large_file(large)
    }

    fn put_xml(&mut self, name: &str, xml: &str) -> std::io::Result<()> {
        self.zip.start_file(name, Self::opts(true, false))?;
        self.zip.write_all(xml.as_bytes())
    }

    fn put_media(&mut self, ext: &'static str, bytes: &[u8]) -> std::io::Result<String> {
        self.media_count += 1;
        let name = format!("media{}.{ext}", self.media_count);
        self.zip.start_file(format!("ppt/media/{name}"), Self::opts(false, bytes.len() as u64 >= 0xFFFF_0000))?;
        self.zip.write_all(bytes)?;
        self.defaults.insert(ext, content_type_for(ext));
        Ok(name)
    }

    fn push_slide(&mut self, body: String, rel_items: Vec<(String, String, String)>, layout: usize, timing: &str) {
        let n = self.slides.len() + 1;
        let xml = format!(
            r#"{XML_HEAD}<p:sld {NS}><p:cSld><p:spTree>{SP_TREE_HEAD}{body}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr>{timing}</p:sld>"#
        );
        let mut items: Vec<(String, String, String)> =
            vec![("rId1".into(), REL_LAYOUT.into(), format!("../slideLayouts/slideLayout{layout}.xml"))];
        items.extend(rel_items);
        let refs: Vec<(&str, &str, &str)> = items.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        let _ = n;
        self.slides.push((xml, rels(&refs)));
    }

    fn text_slide(&mut self, ph: &str, text: &str, layout: usize) {
        let body = format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="{ph}"/></p:nvPr></p:nvSpPr><p:spPr/><p:txBody><a:bodyPr/><a:lstStyle/><a:p><a:r><a:rPr lang="ja-JP" altLang="en-US" dirty="0"/><a:t>{}</a:t></a:r></a:p></p:txBody></p:sp>"#,
            esc(text)
        );
        self.push_slide(body, vec![], layout, "");
    }

    /// 1枚目の表紙（フォルダ名）
    pub fn add_title_slide(&mut self, text: &str) {
        self.text_slide("ctrTitle", text, LAYOUT_TITLE);
    }

    /// サブフォルダの区切り
    pub fn add_section_slide(&mut self, text: &str) {
        self.text_slide("title", text, LAYOUT_SECTION);
    }

    pub fn add_picture_slide(&mut self, img: &Prepared, name: &str) -> std::io::Result<()> {
        let media = self.put_media(img.ext, &img.bytes)?;
        let (dw, dh) = img.display_size();
        let p = place(self.slide_w, self.slide_h, dw, dh, self.fit);
        let crop = src_rect(img.exif_orientation, p.crop).unwrap_or_default();
        let body = format!(
            r#"<p:pic><p:nvPicPr><p:cNvPr id="2" name="{n}" descr="{n}"/><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr/></p:nvPicPr><p:blipFill><a:blip r:embed="rId2"/>{crop}<a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr>{x}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
            n = esc(name),
            x = xfrm(&p, img.exif_orientation)
        );
        self.push_slide(body, vec![("rId2".into(), REL_IMAGE.into(), format!("../media/{media}"))], LAYOUT_BLANK, "");
        self.content += 1;
        Ok(())
    }

    /// 動画は中身をそのまま入れる。表紙の絵が無い場合は背景色1色の表紙にする。
    /// stop が true を返したら途中でやめる（大きな動画のコピー中でも「やめる」が効くように）。
    pub fn add_video_slide(&mut self, video: &Path, poster: &Prepared, name: &str, stop: &dyn Fn() -> bool) -> std::io::Result<()> {
        let (ext, ctype) = crate::video::content_type(video);
        // 開けないときは、パワポに何も書き始める前に失敗させる
        let mut f = File::open(video)?;
        let size = f.metadata()?.len();
        self.media_count += 1;
        let vname = format!("media{}.{ext}", self.media_count);
        self.zip.start_file(format!("ppt/media/{vname}"), Self::opts(false, size >= 0xFFFF_0000))?;
        let mut buf = vec![0u8; 4 << 20];
        loop {
            if stop() {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "やめました"));
            }
            let n = std::io::Read::read(&mut f, &mut buf)?;
            if n == 0 {
                break;
            }
            self.zip.write_all(&buf[..n])?;
        }
        self.defaults.insert(ext, ctype);
        let poster_name = self.put_media(poster.ext, &poster.bytes)?;

        // 動画は切らずに全体を見せる
        let p = place(self.slide_w, self.slide_h, poster.width, poster.height, Fit::Contain);
        let body = format!(
            r#"<p:pic><p:nvPicPr><p:cNvPr id="2" name="{n}" descr="{n}"><a:hlinkClick r:id="" action="ppaction://media"/></p:cNvPr><p:cNvPicPr><a:picLocks noChangeAspect="1"/></p:cNvPicPr><p:nvPr><a:videoFile r:link="rId3"/><p:extLst><p:ext uri="{{DAA4B4D4-6D71-4841-9C94-3DE7FCFB9230}}"><p14:media xmlns:p14="http://schemas.microsoft.com/office/powerpoint/2010/main" r:embed="rId2"/></p:ext></p:extLst></p:nvPr></p:nvPicPr><p:blipFill><a:blip r:embed="rId4"/><a:stretch><a:fillRect/></a:stretch></p:blipFill><p:spPr>{x}<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
            n = esc(name),
            x = xfrm(&p, 1)
        );
        let timing = r#"<p:timing><p:tnLst><p:par><p:cTn id="1" dur="indefinite" restart="never" nodeType="tmRoot"><p:childTnLst><p:video><p:cMediaNode vol="80000"><p:cTn id="2" fill="hold" display="0"><p:stCondLst><p:cond delay="indefinite"/></p:stCondLst></p:cTn><p:tgtEl><p:spTgt spid="2"/></p:tgtEl></p:cMediaNode></p:video></p:childTnLst></p:cTn></p:par></p:tnLst></p:timing>"#;
        self.push_slide(
            body,
            vec![
                ("rId2".into(), REL_MEDIA.into(), format!("../media/{vname}")),
                ("rId3".into(), REL_VIDEO.into(), format!("../media/{vname}")),
                ("rId4".into(), REL_IMAGE.into(), format!("../media/{poster_name}")),
            ],
            LAYOUT_BLANK,
            timing,
        );
        self.content += 1;
        Ok(())
    }

    /// 残りの部品（スライド本体・マスター・テーマなど）を書いて閉じる。
    pub fn finish(mut self, title: &str) -> std::io::Result<()> {
        let slides = std::mem::take(&mut self.slides);
        for (i, (xml, rel)) in slides.iter().enumerate() {
            self.put_xml(&format!("ppt/slides/slide{}.xml", i + 1), xml)?;
            self.put_xml(&format!("ppt/slides/_rels/slide{}.xml.rels", i + 1), rel)?;
        }
        let n = slides.len();

        // [Content_Types].xml
        let mut ct = format!(r#"{XML_HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">"#);
        for (ext, t) in &self.defaults {
            ct.push_str(&format!(r#"<Default Extension="{ext}" ContentType="{t}"/>"#));
        }
        let ov = |part: &str, t: &str| format!(r#"<Override PartName="{part}" ContentType="{t}"/>"#);
        let pml = "application/vnd.openxmlformats-officedocument.presentationml";
        ct.push_str(&ov("/ppt/presentation.xml", &format!("{pml}.presentation.main+xml")));
        ct.push_str(&ov("/ppt/slideMasters/slideMaster1.xml", &format!("{pml}.slideMaster+xml")));
        for l in 1..=3 {
            ct.push_str(&ov(&format!("/ppt/slideLayouts/slideLayout{l}.xml"), &format!("{pml}.slideLayout+xml")));
        }
        for i in 1..=n {
            ct.push_str(&ov(&format!("/ppt/slides/slide{i}.xml"), &format!("{pml}.slide+xml")));
        }
        ct.push_str(&ov("/ppt/theme/theme1.xml", "application/vnd.openxmlformats-officedocument.theme+xml"));
        ct.push_str(&ov("/ppt/presProps.xml", &format!("{pml}.presProps+xml")));
        ct.push_str(&ov("/ppt/viewProps.xml", &format!("{pml}.viewProps+xml")));
        ct.push_str(&ov("/ppt/tableStyles.xml", &format!("{pml}.tableStyles+xml")));
        ct.push_str(&ov("/docProps/core.xml", "application/vnd.openxmlformats-package.core-properties+xml"));
        ct.push_str(&ov("/docProps/app.xml", "application/vnd.openxmlformats-officedocument.extended-properties+xml"));
        ct.push_str("</Types>");
        self.put_xml("[Content_Types].xml", &ct)?;

        self.put_xml(
            "_rels/.rels",
            &rels(&[
                ("rId1", "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument", "ppt/presentation.xml"),
                ("rId2", "http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties", "docProps/core.xml"),
                ("rId3", "http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties", "docProps/app.xml"),
            ]),
        )?;

        // presentation.xml
        let mut ids = String::new();
        let mut prels: Vec<(String, String, String)> = vec![
            ("rId1".into(), "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster".into(), "slideMasters/slideMaster1.xml".into()),
            ("rId2".into(), "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme".into(), "theme/theme1.xml".into()),
            ("rId3".into(), "http://schemas.openxmlformats.org/officeDocument/2006/relationships/presProps".into(), "presProps.xml".into()),
            ("rId4".into(), "http://schemas.openxmlformats.org/officeDocument/2006/relationships/viewProps".into(), "viewProps.xml".into()),
            ("rId5".into(), "http://schemas.openxmlformats.org/officeDocument/2006/relationships/tableStyles".into(), "tableStyles.xml".into()),
        ];
        for i in 1..=n {
            ids.push_str(&format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 255 + i, 10 + i));
            prels.push((
                format!("rId{}", 10 + i),
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide".into(),
                format!("slides/slide{i}.xml"),
            ));
        }
        let (sw, sh) = (self.slide_w, self.slide_h);
        let sld_type = if sw == 9_144_000 { r#" type="screen4x3""# } else { "" };
        let pres = format!(
            r#"{XML_HEAD}<p:presentation {NS} saveSubsetFonts="1"><p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rId1"/></p:sldMasterIdLst><p:sldIdLst>{ids}</p:sldIdLst><p:sldSz cx="{sw}" cy="{sh}"{sld_type}/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#
        );
        self.put_xml("ppt/presentation.xml", &pres)?;
        let refs: Vec<(&str, &str, &str)> = prels.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        self.put_xml("ppt/_rels/presentation.xml.rels", &rels(&refs))?;

        self.put_xml("ppt/presProps.xml", &format!(r#"{XML_HEAD}<p:presentationPr {NS}/>"#))?;
        self.put_xml(
            "ppt/viewProps.xml",
            &format!(r#"{XML_HEAD}<p:viewPr {NS}><p:normalViewPr><p:restoredLeft sz="15620"/><p:restoredTop sz="94660"/></p:normalViewPr><p:gridSpacing cx="72008" cy="72008"/></p:viewPr>"#),
        )?;
        self.put_xml(
            "ppt/tableStyles.xml",
            &format!(r#"{XML_HEAD}<a:tblStyleLst xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" def="{{5C22544A-7EE6-4342-B048-85BDC9FD1C3A}}"/>"#),
        )?;

        let master = master_xml(sw, sh, self.bg);
        self.put_xml("ppt/slideMasters/slideMaster1.xml", &master)?;
        let theme_rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme";
        let mut mrels: Vec<(String, String, String)> = (1..=3)
            .map(|l| (format!("rId{l}"), REL_LAYOUT.to_string(), format!("../slideLayouts/slideLayout{l}.xml")))
            .collect();
        mrels.push(("rId4".into(), theme_rel.into(), "../theme/theme1.xml".into()));
        let refs: Vec<(&str, &str, &str)> = mrels.iter().map(|(a, b, c)| (a.as_str(), b.as_str(), c.as_str())).collect();
        self.put_xml("ppt/slideMasters/_rels/slideMaster1.xml.rels", &rels(&refs))?;
        let master_rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/slideMaster";
        for (l, xml) in layouts_xml(sw, sh).into_iter().enumerate() {
            self.put_xml(&format!("ppt/slideLayouts/slideLayout{}.xml", l + 1), &xml)?;
            self.put_xml(
                &format!("ppt/slideLayouts/_rels/slideLayout{}.xml.rels", l + 1),
                &rels(&[("rId1", master_rel, "../slideMasters/slideMaster1.xml")]),
            )?;
        }
        self.put_xml("ppt/theme/theme1.xml", THEME)?;

        let now = now_w3c();
        self.put_xml(
            "docProps/core.xml",
            &format!(
                r#"{XML_HEAD}<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:dcmitype="http://purl.org/dc/dcmitype/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>{}</dc:title><dc:creator>SEVENTHWELL folderdeck</dc:creator><cp:lastModifiedBy>SEVENTHWELL folderdeck</cp:lastModifiedBy><dcterms:created xsi:type="dcterms:W3CDTF">{now}</dcterms:created><dcterms:modified xsi:type="dcterms:W3CDTF">{now}</dcterms:modified></cp:coreProperties>"#,
                esc(title)
            ),
        )?;
        self.put_xml(
            "docProps/app.xml",
            &format!(
                r#"{XML_HEAD}<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes"><Application>folderdeck</Application><Slides>{n}</Slides><Company>SEVENTHWELL</Company></Properties>"#
            ),
        )?;

        let inner = self.zip.finish().map_err(std::io::Error::other)?;
        let file = inner.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()
    }
}

fn content_type_for(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => "image/jpeg",
    }
}

fn now_w3c() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // 1970-01-01 からの日数を年月日に（Howard Hinnant の方法）
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn master_xml(sw: i64, sh: i64, bg: Background) -> String {
    let (bgc, tx) = (bg.hex(), bg.text_hex());
    let (tx_x, tx_w, tx_y, tx_h) = (sw / 12, sw * 10 / 12, sh / 3, sh / 3);
    let font = |sz: u32| {
        format!(
            r#"<a:defRPr sz="{sz}" kern="1200"><a:solidFill><a:srgbClr val="{tx}"/></a:solidFill><a:latin typeface="+mj-lt"/><a:ea typeface="+mj-ea"/><a:cs typeface="+mj-cs"/></a:defRPr>"#
        )
    };
    format!(
        r#"{XML_HEAD}<p:sldMaster {NS}><p:cSld><p:bg><p:bgPr><a:solidFill><a:srgbClr val="{bgc}"/></a:solidFill><a:effectLst/></p:bgPr></p:bg><p:spTree>{SP_TREE_HEAD}<p:sp><p:nvSpPr><p:cNvPr id="2" name="Title Placeholder 1"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="title"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="{tx_x}" y="{tx_y}"/><a:ext cx="{tx_w}" cy="{tx_h}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr><p:txBody><a:bodyPr vert="horz" lIns="91440" tIns="45720" rIns="91440" bIns="45720" rtlCol="0" anchor="ctr"><a:normAutofit/></a:bodyPr><a:lstStyle/><a:p><a:r><a:rPr lang="ja-JP" altLang="en-US"/><a:t>タイトル</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/><p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId1"/><p:sldLayoutId id="2147483650" r:id="rId2"/><p:sldLayoutId id="2147483651" r:id="rId3"/></p:sldLayoutIdLst><p:txStyles><p:titleStyle><a:lvl1pPr algn="ctr" defTabSz="914400" rtl="0" eaLnBrk="1" latinLnBrk="0" hangingPunct="1"><a:lnSpc><a:spcPct val="90000"/></a:lnSpc><a:spcBef><a:spcPct val="0"/></a:spcBef><a:buNone/>{t}</a:lvl1pPr></p:titleStyle><p:bodyStyle><a:lvl1pPr marL="0" indent="0" algn="ctr" defTabSz="914400" rtl="0" eaLnBrk="1" latinLnBrk="0" hangingPunct="1"><a:buNone/>{b}</a:lvl1pPr></p:bodyStyle><p:otherStyle><a:lvl1pPr marL="0" algn="l" defTabSz="914400" rtl="0" eaLnBrk="1" latinLnBrk="0" hangingPunct="1">{o}</a:lvl1pPr></p:otherStyle></p:txStyles></p:sldMaster>"#,
        t = font(4400),
        b = font(2400),
        o = font(1800)
    )
}

fn layouts_xml(sw: i64, sh: i64) -> Vec<String> {
    let ph = |id: u32, name: &str, typ: &str, x: i64, y: i64, w: i64, h: i64, sz: u32, anchor: &str| {
        format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{name}"/><p:cNvSpPr><a:spLocks noGrp="1"/></p:cNvSpPr><p:nvPr><p:ph type="{typ}"/></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{w}" cy="{h}"/></a:xfrm></p:spPr><p:txBody><a:bodyPr anchor="{anchor}"><a:normAutofit/></a:bodyPr><a:lstStyle><a:lvl1pPr algn="ctr"><a:defRPr sz="{sz}"/></a:lvl1pPr></a:lstStyle><a:p><a:r><a:rPr lang="ja-JP" altLang="en-US"/><a:t>タイトル</a:t></a:r></a:p></p:txBody></p:sp>"#
        )
    };
    let title = ph(2, "Title 1", "ctrTitle", sw / 12, sh * 3 / 10, sw * 10 / 12, sh * 4 / 10, 5400, "ctr");
    let section = ph(2, "Title 1", "title", sw / 12, sh * 3 / 10, sw * 10 / 12, sh * 4 / 10, 4000, "ctr");
    let wrap = |typ: &str, name: &str, tree: &str| {
        format!(
            r#"{XML_HEAD}<p:sldLayout {NS} type="{typ}" preserve="1"><p:cSld name="{name}"><p:spTree>{SP_TREE_HEAD}{tree}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>"#
        )
    };
    vec![
        wrap("title", "タイトル スライド", &title),
        wrap("secHead", "セクション見出し", &section),
        wrap("blank", "白紙", ""),
    ]
}

const THEME: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="folderdeck"><a:themeElements><a:clrScheme name="folderdeck"><a:dk1><a:srgbClr val="000000"/></a:dk1><a:lt1><a:srgbClr val="FFFFFF"/></a:lt1><a:dk2><a:srgbClr val="1B1D21"/></a:dk2><a:lt2><a:srgbClr val="E9ECEF"/></a:lt2><a:accent1><a:srgbClr val="0E7C66"/></a:accent1><a:accent2><a:srgbClr val="3D434A"/></a:accent2><a:accent3><a:srgbClr val="9AA3AC"/></a:accent3><a:accent4><a:srgbClr val="C9CED4"/></a:accent4><a:accent5><a:srgbClr val="1F4FE0"/></a:accent5><a:accent6><a:srgbClr val="F2A33A"/></a:accent6><a:hlink><a:srgbClr val="0E7C66"/></a:hlink><a:folHlink><a:srgbClr val="3D434A"/></a:folHlink></a:clrScheme><a:fontScheme name="folderdeck"><a:majorFont><a:latin typeface="Segoe UI"/><a:ea typeface=""/><a:cs typeface=""/><a:font script="Jpan" typeface="Yu Gothic"/></a:majorFont><a:minorFont><a:latin typeface="Segoe UI"/><a:ea typeface=""/><a:cs typeface=""/><a:font script="Jpan" typeface="Yu Gothic"/></a:minorFont></a:fontScheme><a:fmtScheme name="folderdeck"><a:fillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:fillStyleLst><a:lnStyleLst><a:ln w="6350"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="12700"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln><a:ln w="19050"><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:ln></a:lnStyleLst><a:effectStyleLst><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle><a:effectStyle><a:effectLst/></a:effectStyle></a:effectStyleLst><a:bgFillStyleLst><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill><a:solidFill><a:schemeClr val="phClr"/></a:solidFill></a:bgFillStyleLst></a:fmtScheme></a:themeElements><a:objectDefaults/><a:extraClrSchemeLst/></a:theme>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contain_centers_without_distortion() {
        let p = place(12_192_000, 6_858_000, 3000, 4000, Fit::Contain);
        assert_eq!(p.cy, 6_858_000);
        assert_eq!(p.cx, 5_143_500);
        assert_eq!(p.x, (12_192_000 - 5_143_500) / 2);
        assert_eq!(p.y, 0);
    }

    #[test]
    fn cover_crops_evenly() {
        let p = place(12_192_000, 6_858_000, 4000, 4000, Fit::Cover);
        assert_eq!((p.x, p.y, p.cx, p.cy), (0, 0, 12_192_000, 6_858_000));
        assert!(p.crop[0] == 0.0 && (p.crop[1] - 0.21875).abs() < 1e-9);
    }

    #[test]
    fn rotated_frame_keeps_center() {
        // 縦向き写真（元データは横長4000x3000、向き6）
        let p = place(12_192_000, 6_858_000, 3000, 4000, Fit::Contain);
        let x = xfrm(&p, 6);
        assert!(x.contains(r#"rot="5400000""#));
        assert!(x.contains(&format!(r#"cx="{}" cy="{}""#, p.cy, p.cx)));
        // 上下を切る指定は、向き6だと元画像の左右を切る指定になる
        let r = src_rect(6, [0.0, 0.1, 0.0, 0.1]).unwrap();
        assert_eq!(r, r#"<a:srcRect l="10000" t="0" r="10000" b="0"/>"#);
    }

    #[test]
    fn video_copy_can_be_stopped() {
        let dir = std::env::temp_dir().join(format!("fd-vid-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("v.mp4");
        std::fs::write(&video, vec![0u8; 10 << 20]).unwrap();
        let poster = crate::convert::encode_jpeg(&image::RgbImage::new(16, 9), None).unwrap();
        let mut w = PptxWriter::create(&dir.join("o.pptx"), Aspect::Wide, Fit::Contain, Background::White).unwrap();
        let e = w.add_video_slide(&video, &poster, "v", &|| true).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::Interrupted);
        assert_eq!(w.content_count(), 0);
        // 開けない動画は、パワポに何も書き始めずに失敗する
        let before = w.media_count;
        assert!(w.add_video_slide(&dir.join("無い.mp4"), &poster, "x", &|| false).is_err());
        assert_eq!(w.media_count, before);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn escapes_text() {
        assert_eq!(esc("A&B <c> \"d\" 'e'\u{1}\u{FFFE}"), "A&amp;B &lt;c&gt; &quot;d&quot; &apos;e&apos;");
    }
}
