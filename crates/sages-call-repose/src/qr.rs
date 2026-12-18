//! Invite QR code, rendered as Repose views rather than an image asset.

use qrcode::{Color as QrColor, QrCode};
use repose_core::prelude::*;
use repose_core::{Color, Modifier, View};
use repose_ui::Box as UiBox;
use repose_ui::{Grid, TextStyle as _, ViewExt};

pub fn matrix(url: &str) -> Option<(usize, Vec<bool>)> {
    let code = QrCode::new(url).ok()?;
    let width = code.width();
    let modules = code
        .to_colors()
        .into_iter()
        .map(|colour| colour == QrColor::Dark)
        .collect();
    Some((width, modules))
}

pub fn invite_qr(url: &str, module: Dp) -> View {
    let Some((width, modules)) = matrix(url) else {
        return UiBox(Modifier::new().size(module * 8.0, module * 8.0)).child(
            repose_ui::Text("QR code unavailable")
                .size(repose_core::Sp(12.0))
                .color(Color::from_rgba(0x80, 0x80, 0x80, 0xFF)),
        );
    };
    let quiet = 4usize;
    let side = width + quiet * 2;
    let cells: Vec<View> = (0..side * side)
        .map(|index| {
            let row = index / side;
            let column = index % side;
            let dark = row >= quiet
                && column >= quiet
                && row < width + quiet
                && column < width + quiet
                && modules[(row - quiet) * width + (column - quiet)];
            UiBox(Modifier::new().size(module, module)).child(if dark {
                repose_core::View::new(0, repose_core::ViewKind::Box)
                    .modifier(Modifier::new().fill_max_size().background(Color::BLACK))
            } else {
                repose_core::View::new(0, repose_core::ViewKind::Box)
                    .modifier(Modifier::new().fill_max_size().background(Color::WHITE))
            })
        })
        .collect();
    Grid(
        side,
        Modifier::new().width(Dp(module.0 * side as f32)),
        cells,
        Dp::ZERO,
        Dp::ZERO,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_matrix_is_generated_and_is_square() {
        let (width, modules) = matrix("https://matrix.to/#/!room:example.org").unwrap();
        assert!(width >= 21);
        assert_eq!(modules.len(), width * width);
        assert!(modules.iter().any(|dark| *dark));
    }
}
