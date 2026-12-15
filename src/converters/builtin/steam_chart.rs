//! Steam fiyat geçmişi grafiği (PNG). Steam kartı bunu ek dosya olarak gönderir ve kartın içindeki
//! galeride gösterir. Basamaklı çizgi: tam fiyat mavi, indirimli dönemler yeşil (Steam'in kendi
//! indirim rengi); kesikli yeşil çizgi pencerenin en düşük fiyatı. Eksen yazıları gömülü Inter alt
//! kümesiyle (rakam, Latin, Türkçe harfler) çizilir; ağ ya da sistem fontu kullanılmaz.

use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, MetadataProvider};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Rect, Stroke, StrokeDash,
    Transform,
};

/// Inter Medium (OFL 1.1, `src/assets/Inter-OFL.txt`), yalnızca ASCII + Türkçe harfler.
static FONT: &[u8] = include_bytes!("../../assets/inter-medium-subset.ttf");

/// Discord galeride ~550 px genişlikte gösterir; iki kat çözünürlük yazıyı keskin tutar.
const WIDTH: u32 = 1100;
const HEIGHT: u32 = 360;
const LEFT: f32 = 120.0;
const RIGHT: f32 = 36.0;
const TOP: f32 = 30.0;
const BOTTOM: f32 = 62.0;
const LABEL_PX: f32 = 22.0;

const BACKGROUND: (u8, u8, u8) = (0x17, 0x1d, 0x25);
const GRID: (u8, u8, u8, u8) = (0xff, 0xff, 0xff, 0x12);
const FULL: (u8, u8, u8) = (0x66, 0xc0, 0xf4);
const SALE: (u8, u8, u8) = (0xa4, 0xd0, 0x07);
const MUTED: (u8, u8, u8) = (0x8f, 0x98, 0xa0);
const LIGHT: (u8, u8, u8) = (0xc7, 0xd5, 0xe0);

const MONTHS: [&str; 12] = [
    "Oca", "Şub", "Mar", "Nis", "May", "Haz", "Tem", "Ağu", "Eyl", "Eki", "Kas", "Ara",
];

/// Fiyat değişimi: o andan bir sonrakine dek geçerli fiyat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PricePoint {
    /// Unix saniye.
    pub at: i64,
    pub cents: u64,
    /// İndirim yüzdesi; 0 tam fiyat.
    pub discount: u8,
}

/// Grafiği PNG olarak çizer. En az iki fiyat değişimi ya da tek değişimden sonra geçen süre
/// gerekir; çizilecek bir şey yoksa `None`. `money` tutarı eksen yazısına çevirir (`$8.25`).
pub fn render(points: &[PricePoint], now: i64, money: impl Fn(u64) -> String) -> Option<Vec<u8>> {
    let points = merge(points);
    let first = points.first()?;
    let end = now.max(points.last()?.at);
    if end <= first.at || points.iter().all(|p| p.cents == 0) {
        return None;
    }
    let font = FontRef::new(FONT).ok()?;
    let mut pixmap = Pixmap::new(WIDTH, HEIGHT)?;
    pixmap.fill(rgb(BACKGROUND));

    let max = points.iter().map(|p| p.cents).max()?;
    let low = points.iter().map(|p| p.cents).min()?;
    let plot = Plot {
        start: first.at,
        end,
        ceiling: max as f32 * 1.15,
    };
    let baseline = plot.y(0);

    // Yatay kılavuzlar: taban, tam fiyat, en düşük fiyat.
    hline(&mut pixmap, baseline, GRID, None);
    hline(&mut pixmap, plot.y(max), GRID, None);
    if low < max {
        hline(
            &mut pixmap,
            plot.y(low),
            (SALE.0, SALE.1, SALE.2, 0x8c),
            Some(StrokeDash::new(vec![7.0, 7.0], 0.0)?),
        );
    }

    // Dolgu ve çizgi parça parça: her parçanın rengi o dönemin indirim durumundan gelir.
    let segments: Vec<(f32, f32, f32, bool)> = points
        .iter()
        .enumerate()
        .map(|(index, p)| {
            let until = points.get(index + 1).map_or(end, |next| next.at);
            (plot.x(p.at), plot.x(until), plot.y(p.cents), p.discount > 0)
        })
        .collect();
    for &(x0, x1, y, sale) in &segments {
        if let Some(rect) = Rect::from_ltrb(x0, y, x1.max(x0 + 1.0), baseline) {
            let (r, g, b) = if sale { SALE } else { FULL };
            fill_rect(&mut pixmap, rect, (r, g, b, 0x24));
        }
    }
    let stroke = Stroke {
        width: 3.0,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let mut joins = PathBuilder::new();
    for pair in segments.windows(2) {
        let (_, x1, y0, _) = pair[0];
        let (_, _, y1, _) = pair[1];
        joins.move_to(x1, y0);
        joins.line_to(x1, y1);
    }
    if let Some(path) = joins.finish() {
        let (r, g, b) = FULL;
        pixmap.stroke_path(
            &path,
            &paint((r, g, b, 0x99)),
            &stroke,
            Transform::identity(),
            None,
        );
    }
    for &(x0, x1, y, sale) in &segments {
        let mut line = PathBuilder::new();
        line.move_to(x0, y);
        line.line_to(x1, y);
        if let Some(path) = line.finish() {
            let (r, g, b) = if sale { SALE } else { FULL };
            pixmap.stroke_path(
                &path,
                &paint((r, g, b, 0xff)),
                &stroke,
                Transform::identity(),
                None,
            );
        }
    }

    // Şimdiki fiyat: sağ uçta halkalı nokta.
    let &(_, x_now, y_now, sale_now) = segments.last()?;
    let (r, g, b) = if sale_now { SALE } else { FULL };
    for (radius, alpha) in [(11.0, 0x40), (6.0, 0xff)] {
        if let Some(dot) = PathBuilder::from_circle(x_now, y_now, radius) {
            pixmap.fill_path(
                &dot,
                &paint((r, g, b, alpha)),
                FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
    }

    // Fiyat yazıları solda, kılavuz hizasında. Birbirine çok yakınsa en düşük fiyat alta kayar.
    let label_x = LEFT - 16.0;
    let full_y = plot.y(max);
    draw_text(
        &mut pixmap,
        &font,
        &money(max),
        label_x,
        full_y,
        Align::Right,
        LIGHT,
    );
    if low < max {
        let low_y = plot.y(low).max(full_y + LABEL_PX + 2.0);
        draw_text(
            &mut pixmap,
            &font,
            &money(low),
            label_x,
            low_y,
            Align::Right,
            SALE,
        );
    }

    draw_months(&mut pixmap, &font, &plot, baseline);
    pixmap.encode_png().ok()
}

fn draw_months(pixmap: &mut Pixmap, font: &FontRef<'_>, plot: &Plot, baseline: f32) {
    // Ay işaretleri: en çok 8 yazı; ocak ayı (ve ilk işaret) yılı gösterir.
    let ticks = month_ticks(plot.start, plot.end);
    let step = match ticks.len() {
        0..=8 => 1,
        9..=16 => 2,
        17..=24 => 3,
        25..=48 => 6,
        _ => 12,
    };
    let mut first_label = true;
    for (at, year, month) in ticks {
        if month % step != 0 {
            continue;
        }
        let x = plot.x(at);
        if x < LEFT + 24.0 || x > WIDTH as f32 - RIGHT - 24.0 {
            continue;
        }
        vline(pixmap, x, baseline);
        let label = if month == 0 || first_label {
            year.to_string()
        } else {
            MONTHS[month as usize].to_string()
        };
        first_label = false;
        draw_text(
            pixmap,
            font,
            &label,
            x,
            baseline + 34.0,
            Align::Center,
            MUTED,
        );
    }
}

/// Aynı fiyatın art arda gelen kayıtlarını birleştirir (SteamDB aynı indirimi iki kez yazabilir).
pub(super) fn merge(points: &[PricePoint]) -> Vec<PricePoint> {
    let mut sorted = points.to_vec();
    sorted.sort_by_key(|p| p.at);
    let mut out: Vec<PricePoint> = Vec::with_capacity(sorted.len());
    for p in sorted {
        if out
            .last()
            .is_some_and(|last| last.cents == p.cents && last.discount == p.discount)
        {
            continue;
        }
        out.push(p);
    }
    out
}

struct Plot {
    start: i64,
    end: i64,
    /// Y ekseninin tepesi (cent); taban her zaman sıfırdır, indirimin derinliği görünsün diye.
    ceiling: f32,
}

impl Plot {
    fn x(&self, at: i64) -> f32 {
        let span = (self.end - self.start).max(1) as f32;
        LEFT + (at - self.start) as f32 / span * (WIDTH as f32 - LEFT - RIGHT)
    }
    fn y(&self, cents: u64) -> f32 {
        let height = HEIGHT as f32 - TOP - BOTTOM;
        TOP + height * (1.0 - cents as f32 / self.ceiling.max(1.0))
    }
}

/// `start`–`end` arasındaki her ayın ilk günü: (unix, yıl, 0 tabanlı ay). Saat dilimi Türkiye (UTC+3).
fn month_ticks(start: i64, end: i64) -> Vec<(i64, i32, u8)> {
    let offset = time::UtcOffset::from_hms(3, 0, 0).unwrap_or(time::UtcOffset::UTC);
    let Ok(begin) = time::OffsetDateTime::from_unix_timestamp(start) else {
        return Vec::new();
    };
    let begin = begin.to_offset(offset);
    let (mut year, mut month) = (begin.year(), u8::from(begin.month()));
    let mut ticks = Vec::new();
    loop {
        // Bir sonraki ayın ilk günü.
        if month == 12 {
            year += 1;
            month = 1;
        } else {
            month += 1;
        }
        let Ok(m) = time::Month::try_from(month) else {
            break;
        };
        let Ok(date) = time::Date::from_calendar_date(year, m, 1) else {
            break;
        };
        let at = date.midnight().assume_offset(offset).unix_timestamp();
        if at > end || ticks.len() > 240 {
            break;
        }
        ticks.push((at, year, month - 1));
    }
    ticks
}

fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::from_rgba8(r, g, b, 0xff)
}

fn paint((r, g, b, a): (u8, u8, u8, u8)) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(r, g, b, a);
    paint.anti_alias = true;
    paint
}

/// Dikdörtgeni yol olarak doldurur. `Pixmap::fill_rect`'in kenar yumuşatmalı yolu piksel altı
/// genişlikte (kısa indirim dönemi) iç `debug_assert`'e takılıyordu.
fn fill_rect(pixmap: &mut Pixmap, rect: Rect, color: (u8, u8, u8, u8)) {
    let path = PathBuilder::from_rect(rect);
    pixmap.fill_path(
        &path,
        &paint(color),
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

fn hline(pixmap: &mut Pixmap, y: f32, color: (u8, u8, u8, u8), dash: Option<StrokeDash>) {
    let mut line = PathBuilder::new();
    line.move_to(LEFT, y);
    line.line_to(WIDTH as f32 - RIGHT, y);
    if let Some(path) = line.finish() {
        let stroke = Stroke {
            width: 2.0,
            dash,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &paint(color), &stroke, Transform::identity(), None);
    }
}

/// Ay işaretinin tabandaki kısa çentiği.
fn vline(pixmap: &mut Pixmap, x: f32, baseline: f32) {
    if let Some(rect) = Rect::from_xywh(x - 1.0, baseline, 2.0, 8.0) {
        fill_rect(pixmap, rect, GRID);
    }
}

#[derive(Clone, Copy)]
enum Align {
    Right,
    Center,
}

/// Yazıyı `y` dikey ortası olacak şekilde çizer: glif çizgileri tiny-skia yoluna çevrilip
/// kenar yumuşatmalı doldurulur.
#[expect(
    clippy::many_single_char_names,
    reason = "x/y çizim koordinatları ve glif `g`, geometri kodunun yerleşik adları"
)]
fn draw_text(
    pixmap: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    x: f32,
    y: f32,
    align: Align,
    color: (u8, u8, u8),
) {
    let size = Size::new(LABEL_PX);
    let charmap = font.charmap();
    let advances = font.glyph_metrics(size, LocationRef::default());
    let outlines = font.outline_glyphs();
    let glyphs: Vec<_> = text.chars().filter_map(|c| charmap.map(c)).collect();
    let width: f32 = glyphs
        .iter()
        .map(|g| advances.advance_width(*g).unwrap_or(0.0))
        .sum();
    let mut caret = match align {
        Align::Right => x - width,
        Align::Center => x - width / 2.0,
    };
    // Büyük harf yüksekliğinin yarısı kadar aşağı: rakamlar kılavuzun tam ortasına oturur.
    let ascent = font.metrics(size, LocationRef::default()).ascent;
    let baseline = y + ascent * 0.36;
    let mut pen = Pen {
        path: PathBuilder::new(),
        x: 0.0,
        y: baseline,
    };
    for glyph in glyphs {
        pen.x = caret;
        if let Some(outline) = outlines.get(glyph) {
            let _ = outline.draw(
                DrawSettings::unhinted(size, LocationRef::default()),
                &mut pen,
            );
        }
        caret += advances.advance_width(glyph).unwrap_or(0.0);
    }
    if let Some(path) = pen.path.finish() {
        let (r, g, b) = color;
        pixmap.fill_path(
            &path,
            &paint((r, g, b, 0xff)),
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

/// Font birimleri y yukarı; görüntüde y aşağı: dikey eksen çevrilir.
struct Pen {
    path: PathBuilder,
    x: f32,
    y: f32,
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(self.x + x, self.y - y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(self.x + x, self.y - y);
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.path
            .quad_to(self.x + cx0, self.y - cy0, self.x + x, self.y - y);
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.path.cubic_to(
            self.x + cx0,
            self.y - cy0,
            self.x + cx1,
            self.y - cy1,
            self.x + x,
            self.y - y,
        );
    }
    fn close(&mut self) {
        self.path.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point_at(day: i64, cents: u64, discount: u8) -> PricePoint {
        PricePoint {
            at: 1_734_000_000 + day * 86_400,
            cents,
            discount,
        }
    }

    #[test]
    fn renders_a_png_for_a_price_history() {
        let points = [
            point_at(0, 825, 0),
            point_at(30, 330, 60),
            point_at(37, 825, 0),
            point_at(300, 206, 75),
            point_at(310, 825, 0),
        ];
        let png = render(&points, 1_734_000_000 + 400 * 86_400, |c| {
            format!("${}.{:02}", c / 100, c % 100)
        })
        .expect("grafik");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(png.len() < 200_000, "PNG çok büyük: {}", png.len());
    }

    #[test]
    fn hour_long_sales_in_a_long_history_do_not_break_drawing() {
        // İki yıllık pencerede bir saatlik indirim piksel altı genişlikte kalır.
        let mut points = vec![point_at(0, 3499, 0)];
        for day in (10..700).step_by(23) {
            let start = point_at(day, 2799, 20);
            points.push(start);
            points.push(PricePoint {
                at: start.at + 3_600,
                cents: 3499,
                discount: 0,
            });
            points.push(PricePoint {
                at: start.at + 3_601,
                cents: 2449,
                discount: 30,
            });
            points.push(PricePoint {
                at: start.at + 7_000,
                cents: 3499,
                discount: 0,
            });
        }
        let png = render(&points, 1_734_000_000 + 730 * 86_400, |c| c.to_string());
        assert!(png.is_some());
    }

    #[test]
    fn nothing_to_draw_without_a_time_span_or_price() {
        let money = |c: u64| c.to_string();
        assert!(render(&[], 10, money).is_none());
        assert!(render(&[point_at(0, 0, 0)], 1_734_000_000 + 86_400, money).is_none());
        let p = point_at(0, 500, 0);
        assert!(render(&[p], p.at, money).is_none());
    }

    #[test]
    fn repeated_identical_records_are_merged() {
        let merged = merge(&[
            point_at(0, 825, 0),
            point_at(1, 280, 66),
            point_at(1, 280, 66),
            point_at(2, 825, 0),
        ]);
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn month_ticks_start_after_the_first_point() {
        // 2024-12-12 → 2025-03-20: Oca, Şub, Mar.
        let ticks = month_ticks(1_734_026_546, 1_742_493_672);
        let months: Vec<u8> = ticks.iter().map(|t| t.2).collect();
        assert_eq!(months, vec![0, 1, 2]);
        assert_eq!(ticks[0].1, 2025);
    }
}
