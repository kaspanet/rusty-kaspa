use kaspa_field_tower::{Base, FieldOp, Tower, TowerError};

include!("support/mod17.rs");

#[test]
fn scales_and_multiplies_in_a_recursive_tower() {
    // x² = 3, y² = 1 + x. Coefficients are ordered as 1, x, y, xy.
    let mut tower = Tower::new(Mod17, &[2, 3, 0, 2, 1, 1, 0, 0]).unwrap();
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
fn promotes_addition_and_subtraction_to_the_larger_level() {
    let mut tower = Tower::new(Mod17, &[2, 3, 0, 2, 1, 1, 0, 0]).unwrap();
    let pair = [1, 2];
    let xy = [0, 0, 0, 1];
    assert_eq!(tower.apply(FieldOp::Add, &pair, &xy).unwrap(), [1, 2, 0, 1]);
    assert_eq!(tower.apply(FieldOp::Sub, &pair, &xy).unwrap(), [1, 2, 0, 16]);
    assert_eq!(tower.apply(FieldOp::Sub, &xy, &pair).unwrap(), [16, 15, 0, 1]);
}

#[test]
fn reduces_dense_and_sparse_quadratics() {
    // (4 + 5x)(6 + 8x) = 24 + 62x + 40x² before reduction.
    for (descriptor, expected) in [([2, 4, 5], [14, 7]), ([2, 4, 0], [14, 11]), ([2, 0, 5], [7, 7]), ([2, 0, 0], [7, 11])] {
        let mut tower = Tower::new(Mod17, &descriptor).unwrap();
        assert_eq!(tower.apply(FieldOp::Mul, &[4, 5], &[6, 8]).unwrap(), expected);
    }
}

#[test]
fn rejects_bad_descriptors_and_operands() {
    // A truncated rule is rejected before examining its first coefficient.
    assert!(matches!(Tower::new(Mod17, &[2, 17]), Err(TowerError::MalformedExtension)));
    assert!(matches!(Tower::new(Mod17, &[2, 3]), Err(TowerError::MalformedExtension)));
    assert!(matches!(Tower::new(Mod17, &[2, 17, 0]), Err(TowerError::NonCanonicalElement)));

    let mut tower = Tower::new(Mod17, &[2, 3, 0]).unwrap();
    assert_eq!(tower.apply(FieldOp::Mul, &[17], &[1, 2]), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(FieldOp::Mul, &[1], &[1, 17]), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(FieldOp::Mul, &[1], &[1, 2, 3]), Err(TowerError::InvalidOperandWidth));
    // Both widths are checked before the first operand is decoded.
    assert_eq!(tower.apply(FieldOp::Add, &[17], &[1, 2, 3]), Err(TowerError::InvalidOperandWidth));
}

#[test]
fn reuses_buffers_across_widths_and_decode_errors() {
    // x² = 3 and y³ = (1 + x) + 2y + (3 + x)y².
    let mut tower = Tower::new(Mod17, &[2, 3, 0, 3, 1, 1, 2, 0, 3, 1]).unwrap();
    let (add, sub, mul) = (FieldOp::Add, FieldOp::Sub, FieldOp::Mul);
    let y_squared = [0, 0, 0, 0, 1, 0];
    let wide = [1, 2, 3, 4, 5, 6];
    let x = [0, 1];

    for (width, products) in [(1, 1), (2, 5), (6, 75)] {
        assert_eq!(tower.operation_counts(mul, width), Ok((width, products)));
        assert_eq!(tower.operation_counts(add, width), Ok((width, 0)));
    }

    // y⁴ reduces first to a multiple of y³ and then to powers below y³.
    assert_eq!(tower.apply(mul, &y_squared, &y_squared).unwrap(), [6, 4, 7, 3, 14, 6]);
    assert_eq!(tower.apply(mul, &wide, &[5, 4, 3, 2, 17, 1]), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(mul, &wide, &[0; 6]).unwrap(), [0; 6]);

    // The right operand and result were wider on the previous call.
    assert_eq!(tower.apply(mul, &[4], &[5]).unwrap(), [3]);
    assert_eq!(tower.apply(mul, &x, &wide).unwrap(), [6, 1, 12, 3, 1, 5]);
    assert_eq!(tower.apply(mul, &wide, &x).unwrap(), [6, 1, 12, 3, 1, 5]);

    assert_eq!(tower.apply(add, &[16, 17], &wide), Err(TowerError::NonCanonicalElement));
    assert_eq!(tower.apply(add, &x, &wide).unwrap(), [1, 3, 3, 4, 5, 6]);
    assert_eq!(tower.apply(sub, &[4], &wide).unwrap(), [3, 15, 14, 13, 12, 11]);
    assert_eq!(tower.apply(sub, &wide, &[4]).unwrap(), [14, 2, 3, 4, 5, 6]);
    assert_eq!(tower.apply(mul, &y_squared, &y_squared).unwrap(), [6, 4, 7, 3, 14, 6]);
}

#[test]
fn accepts_degree_256_from_mixed_layers() {
    let mut descriptor = vec![2, 3, 0, 128];
    descriptor.extend([0; 256]);
    let mut tower = Tower::new(Mod17, &descriptor).unwrap();

    let wide = [9; 256];
    assert_eq!(tower.operation_counts(FieldOp::Mul, wide.len()), Ok((256, 81_920)));
    assert_eq!(tower.apply(FieldOp::Mul, &[2], &wide).unwrap(), [1; 256]);
}

#[test]
fn accepts_degree_255_in_one_layer() {
    // x^255 = 1.
    let mut descriptor = vec![255, 1];
    descriptor.extend([0; 254]);
    let mut tower = Tower::new(Mod17, &descriptor).unwrap();

    let mut x = [0; 255];
    x[1] = 1;
    let mut highest = [0; 255];
    highest[254] = 1;
    let mut one = [0; 255];
    one[0] = 1;
    assert_eq!(tower.apply(FieldOp::Mul, &x, &highest).unwrap(), one);
}

#[test]
fn accepts_eight_quadratic_layers_and_rejects_nine() {
    // x_0² = 1 and x_i² = x_(i-1). The top generator x_7 satisfies x_7^256 = 1.
    let mut descriptor = vec![];
    for stride in [1, 2, 4, 8, 16, 32, 64, 128] {
        descriptor.push(2);
        let start = descriptor.len();
        descriptor.resize(start + 2 * stride, 0);
        descriptor[start + stride / 2] = 1;
    }
    let mut tower = Tower::new(Mod17, &descriptor).unwrap();

    let mut generator = [0; 256];
    generator[128] = 1;
    let mut highest = [0; 256];
    highest[255] = 1;
    let mut one = [0; 256];
    one[0] = 1;
    assert_eq!(tower.operation_counts(FieldOp::Mul, 256), Ok((256, 5u128.pow(8))));
    assert_eq!(tower.apply(FieldOp::Mul, &generator, &highest).unwrap(), one);

    descriptor.push(2);
    descriptor.extend([0; 512]);
    assert!(matches!(Tower::new(Mod17, &descriptor), Err(TowerError::DegreeOverflow)));
}

#[test]
fn rejects_degree_258_from_two_layers() {
    let mut descriptor = vec![3, 0, 0, 0, 86];
    // The degree cap is checked before reading the new layer.
    assert!(matches!(Tower::new(Mod17, &descriptor), Err(TowerError::DegreeOverflow)));
    descriptor.extend([0; 258]);
    assert!(matches!(Tower::new(Mod17, &descriptor), Err(TowerError::DegreeOverflow)));
}
