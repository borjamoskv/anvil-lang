// Shared by constant evaluation and standalone Rust output. Limbs are little-endian.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct U256(pub [u64; 4]);

impl Ord for U256 {
    fn cmp(&self, rhs: &Self) -> core::cmp::Ordering {
        self.0.iter().rev().cmp(rhs.0.iter().rev())
    }
}
impl PartialOrd for U256 {
    fn partial_cmp(&self, rhs: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(rhs))
    }
}

impl From<u128> for U256 {
    fn from(x: u128) -> Self {
        Self([x as u64, (x >> 64) as u64, 0, 0])
    }
}
impl U256 {
    pub fn from_decimal(s: &str) -> Option<Self> {
        if s.is_empty() {
            return None;
        }
        let mut x = Self::default();
        for digit in s.bytes() {
            if !digit.is_ascii_digit() {
                return None;
            }
            let mut carry = u128::from(digit - b'0');
            for part in &mut x.0 {
                let v = u128::from(*part) * 10 + carry;
                *part = v as u64;
                carry = v >> 64;
            }
            if carry != 0 {
                return None;
            }
        }
        Some(x)
    }

    pub fn decimal(mut self) -> String {
        let mut digits = Vec::new();
        loop {
            let mut rem = 0u128;
            for x in self.0.iter_mut().rev() {
                let wide = (rem << 64) | u128::from(*x);
                *x = (wide / 10) as u64;
                rem = wide % 10;
            }
            digits.push(char::from(b'0' + rem as u8));
            if self == Self::default() {
                return digits.into_iter().rev().collect();
            }
        }
    }

    fn shift(self, rhs: Self, left: bool) -> Self {
        if rhs >= Self::from(256) {
            return Self::default();
        }
        let words = (rhs.0[0] / 64) as usize;
        let bits = (rhs.0[0] % 64) as u32;
        let mut result = Self::default();
        for i in 0..4 - words {
            let (src, dst) = if left { (i, i + words) } else { (i + words, i) };
            let x = self.0[src];
            if left {
                result.0[dst] |= x << bits;
                if bits != 0 && dst < 3 {
                    result.0[dst + 1] |= x >> (64 - bits);
                }
            } else {
                result.0[dst] |= x >> bits;
                if bits != 0 && dst > 0 {
                    result.0[dst - 1] |= x << (64 - bits);
                }
            }
        }
        result
    }

    fn div_rem(self, rhs: Self) -> (Self, Self) {
        assert_ne!(rhs, Self::default(), "division by zero");
        let (mut q, mut r) = (Self::default(), Self::default());
        // Before step i the remainder fits in the 255-i already consumed bits.
        for i in (0..256).rev() {
            let mut carry = (self.0[i / 64] >> (i % 64)) & 1;
            for limb in &mut r.0 {
                let next = *limb >> 63;
                *limb = (*limb << 1) | carry;
                carry = next;
            }
            if r >= rhs {
                r -= rhs;
                q.0[i / 64] |= 1u64 << (i % 64);
            }
        }
        (q, r)
    }
}

impl core::ops::Add for U256 {
    type Output = Self;
    fn add(mut self, rhs: Self) -> Self {
        let mut carry = 0u128;
        for (x, y) in self.0.iter_mut().zip(rhs.0) {
            let sum = u128::from(*x) + u128::from(y) + carry;
            *x = sum as u64;
            carry = sum >> 64;
        }
        self
    }
}
impl core::ops::Sub for U256 {
    type Output = Self;
    fn sub(mut self, rhs: Self) -> Self {
        let mut borrow = false;
        for (x, y) in self.0.iter_mut().zip(rhs.0) {
            let (diff, a) = x.overflowing_sub(y);
            let (result, b) = diff.overflowing_sub(u64::from(borrow));
            *x = result;
            borrow = a || b;
        }
        self
    }
}
impl core::ops::Mul for U256 {
    type Output = Self;
    fn mul(self, rhs: Self) -> Self {
        let mut out = Self::default();
        for (i, x) in self.0.iter().enumerate() {
            let mut carry = 0u128;
            for j in 0..4 - i {
                let product =
                    u128::from(*x) * u128::from(rhs.0[j]) + u128::from(out.0[i + j]) + carry;
                out.0[i + j] = product as u64;
                carry = product >> 64;
            }
        }
        out
    }
}

macro_rules! word_op {
    ($trait:ident,$method:ident,$x:ident,$y:ident,$body:expr) => {
        impl core::ops::$trait for U256 {
            type Output = Self;
            fn $method(self, $y: Self) -> Self {
                let $x = self;
                $body
            }
        }
    };
}
word_op!(Div, div, x, y, x.div_rem(y).0);
word_op!(Rem, rem, x, y, x.div_rem(y).1);
word_op!(Shl, shl, x, y, x.shift(y, true));
word_op!(Shr, shr, x, y, x.shift(y, false));
word_op!(
    BitAnd,
    bitand,
    x,
    y,
    Self(core::array::from_fn(|i| x.0[i] & y.0[i]))
);
word_op!(
    BitOr,
    bitor,
    x,
    y,
    Self(core::array::from_fn(|i| x.0[i] | y.0[i]))
);
word_op!(
    BitXor,
    bitxor,
    x,
    y,
    Self(core::array::from_fn(|i| x.0[i] ^ y.0[i]))
);

macro_rules! word_assign {
    ($trait:ident,$method:ident,$op:tt)=>{
        impl core::ops::$trait for U256 {
            fn $method(&mut self, rhs:Self){*self=*self $op rhs;}
        }
    };
}
word_assign!(AddAssign,add_assign,+);
word_assign!(SubAssign,sub_assign,-);
word_assign!(MulAssign,mul_assign,*);
word_assign!(DivAssign,div_assign,/);
word_assign!(RemAssign,rem_assign,%);
word_assign!(BitAndAssign,bitand_assign,&);
word_assign!(BitOrAssign,bitor_assign,|);
word_assign!(BitXorAssign,bitxor_assign,^);
word_assign!(ShlAssign,shl_assign,<<);
word_assign!(ShrAssign,shr_assign,>>);
