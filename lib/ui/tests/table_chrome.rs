//! Automatic table layout against Chrome, from
//! `fixtures/chrome/table.cases.txt` (`table-intrinsic.html`): columns at
//! their cells' min- and max-content widths, a table's width between and
//! beyond them, fixed cell widths constraining their columns, `min-width` /
//! `max-width` on cells, `colspan` cells widening the columns they span
//! (fewest columns first), replaced content with fixed and percentage
//! (compressible) widths, and the separated border model's spacing.

use crate::chrome_cases;

#[test]
fn table_columns_size_as_in_chrome() {
	chrome_cases::assert_cases(include_str!("fixtures/chrome/table.cases.txt"), 58);
}
