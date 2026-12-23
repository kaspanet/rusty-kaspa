use kaspa_field_math::{Base, FieldOp, Tower, TowerError};

struct Mod17;

impl Base for Mod17 {
    type E = u8;

    fn width(&self) -> usize {
        1
    }

    fn decode(&self, bytes: &[u8]) -> Option<u8> {
        match bytes {
            [value] if *value < 17 => Some(*value),
            _ => None,
        }
    }

    fn encode(&self, e: &u8, out: &mut Vec<u8>) {
        out.push(*e);
    }

    fn zero(&self) -> u8 {
        0
    }

    fn add(&self, a: &u8, b: &u8) -> u8 {
        (a + b) % 17
    }

    fn sub(&self, a: &u8, b: &u8) -> u8 {
        (a + 17 - b) % 17
    }

    fn mul(&self, a: &u8, b: &u8) -> u8 {
        ((u16::from(*a) * u16::from(*b)) % 17) as u8
    }
}

#[test]
fn scales_and_multiplies_in_a_recursive_tower() {
    // x² = 3, y² = 1 + x. Coefficients are ordered as 1, x, y, xy.
    let tower = Tower::new(Mod17, &[2, 3, 0, 2, 1, 1, 0, 0]).unwrap();
    let element = [1, 2, 3, 4];
    let scaled = [7, 14, 4, 11];
    assert_eq!(tower.apply(FieldOp::Mul, &[7], &element).unwrap(), scaled);
    assert_eq!(tower.apply(FieldOp::Mul, &element, &[7]).unwrap(), scaled);

    // (xy)² = 3(1 + x) and x(xy) = 3y.
    let xy = [0, 0, 0, 1];
    assert_eq!(tower.apply(FieldOp::Mul, &xy, &xy).unwrap(), [3, 3, 0, 0]);
    assert_eq!(tower.apply(FieldOp::Mul, &[0, 1], &xy).unwrap(), [0, 0, 3, 0]);
}

#[test]
fn reduces_dense_and_sparse_quadratics() {
    // (4 + 5x)(6 + 8x) = 24 + 62x + 40x² before reduction.
    for (descriptor, expected) in [([2, 4, 5], [14, 7]), ([2, 4, 0], [14, 11]), ([2, 0, 5], [7, 7]), ([2, 0, 0], [7, 11])] {
        let tower = Tower::new(Mod17, &descriptor).unwrap();
        assert_eq!(tower.apply(FieldOp::Mul, &[4, 5], &[6, 8]).unwrap(), expected);
    }
}

#[test]
fn rejects_bad_descriptors_and_operands() {
    assert!(matches!(Tower::new(Mod17, &[2, 3]), Err(TowerError::MalformedExtension)));
    assert!(matches!(Tower::new(Mod17, &[2, 17, 0]), Err(TowerError::NonCanonicalElement)));

    let tower = Tower::new(Mod17, &[2, 3, 0]).unwrap();
    assert_eq!(tower.apply(FieldOp::Mul, &[17], &[1, 2]), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(FieldOp::Mul, &[1], &[1, 17]), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(FieldOp::Mul, &[1], &[1, 2, 3]), Err(TowerError::InvalidOperandWidth));
}
