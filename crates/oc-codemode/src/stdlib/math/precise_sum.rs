//! `Math.sumPrecise`: a port of the host's xsum accumulators.

// Math.sumPrecise as the host computes it: WebKit's port of Radford Neal's xsum (WTF/PreciseSum.cpp), including that
// port's rounding of negative sums (an exactly representable negative total can come back one unit larger in
// magnitude). Arrays longer than 1000 elements use the large accumulator, like JavaScriptCore.

const MANTISSA_BITS: i64 = 52;
const EXP_MASK: i64 = (1 << 11) - 1;
const EXP_BIAS: i64 = (1 << 10) - 1;
const MANTISSA_MASK: i64 = (1 << MANTISSA_BITS) - 1;
const SIGN_MASK: i64 = i64::MIN;
const LOW_EXP_BITS: i64 = 5;
const LOW_EXP_MASK: i64 = (1 << LOW_EXP_BITS) - 1;
const SCHUNKS: usize = (1 << 6) + 3;
const LOW_MANTISSA_BITS: i64 = 1 << LOW_EXP_BITS;
const LOW_MANTISSA_MASK: i64 = (1 << LOW_MANTISSA_BITS) - 1;
const SMALL_CARRY_TERMS: i64 = (1 << (63 - MANTISSA_BITS)) - 1;
const LCOUNT_BITS: i64 = 64 - MANTISSA_BITS;
const LCHUNKS: usize = 1 << 12;
/// Above this many elements the host uses the large accumulator.
const PRECISE_SUM_THRESHOLD: usize = 1000;

#[derive(Clone)]
struct SmallAccumulator {
    chunk: [i64; SCHUNKS],
    adds_until_propagate: i64,
    inf: i64,
    nan: i64,
    size_count: usize,
    has_pos_number: bool,
}

impl SmallAccumulator {
    fn new() -> Self {
        SmallAccumulator {
            chunk: [0; SCHUNKS],
            adds_until_propagate: SMALL_CARRY_TERMS,
            inf: 0,
            nan: 0,
            size_count: 0,
            has_pos_number: false,
        }
    }

    fn add_inf_nan(&mut self, ivalue: i64) {
        let mantissa = ivalue & MANTISSA_MASK;
        if mantissa == 0 {
            if self.inf == 0 {
                self.inf = ivalue;
            } else if self.inf != ivalue {
                // Two differing infinities sum to NaN. `ivalue` is a non-zero infinity here, so
                // `inf - inf` is the canonical quiet NaN; spell out the bits directly.
                self.inf = f64::NAN.to_bits() as i64;
            }
        } else if (self.nan & MANTISSA_MASK) <= mantissa {
            self.nan = ivalue & !SIGN_MASK;
        }
    }

    /// Propagates carries; returns the index of the uppermost non-zero chunk (0 when the sum is zero).
    fn carry_propagate(&mut self) -> usize {
        let mut u = SCHUNKS as i64 - 1;
        while 0 <= u && self.chunk[u as usize] == 0 {
            if u == 0 {
                self.adds_until_propagate = SMALL_CARRY_TERMS - 1;
                return 0;
            }
            u -= 1;
        }
        let mut i: i64 = 0;
        let mut uix: i64 = -1;
        'outer: loop {
            let mut c;
            loop {
                c = self.chunk[i as usize];
                if c != 0 {
                    break;
                }
                i += 1;
                if i > u {
                    break;
                }
            }
            if i > u {
                break 'outer;
            }
            let chigh = c >> LOW_MANTISSA_BITS;
            if chigh == 0 {
                uix = i;
                i += 1;
                if i <= u {
                    continue 'outer;
                }
                break 'outer;
            }
            if u == i {
                if chigh == -1 {
                    uix = i;
                    break 'outer;
                }
                u = i + 1;
            }
            let clow = c & LOW_MANTISSA_MASK;
            if clow != 0 {
                uix = i;
            }
            self.chunk[i as usize] = clow;
            if i + 1 >= SCHUNKS as i64 {
                self.add_inf_nan((EXP_MASK << MANTISSA_BITS) | MANTISSA_MASK);
                u = i;
            } else {
                self.chunk[i as usize + 1] = self.chunk[i as usize + 1].wrapping_add(chigh);
            }
            i += 1;
            if i > u {
                break;
            }
        }
        if uix < 0 {
            self.adds_until_propagate = SMALL_CARRY_TERMS - 1;
            return 0;
        }
        while self.chunk[uix as usize] == -1 && uix > 0 {
            let below = uix as usize - 1;
            self.chunk[below] = self.chunk[below].wrapping_add(-(1i64 << LOW_MANTISSA_BITS));
            self.chunk[uix as usize] = 0;
            uix -= 1;
        }
        self.adds_until_propagate = SMALL_CARRY_TERMS - 1;
        uix as usize
    }

    fn add1_no_carry(&mut self, value: f64) {
        let ivalue = value.to_bits() as i64;
        let exp = (ivalue >> MANTISSA_BITS) & EXP_MASK;
        let mut mantissa = ivalue & MANTISSA_MASK;
        let high_exp = (exp >> LOW_EXP_BITS) as usize;
        let mut low_exp = exp & LOW_EXP_MASK;
        if exp == 0 {
            if mantissa == 0 {
                return;
            }
            low_exp = 1;
        } else if exp == EXP_MASK {
            self.add_inf_nan(ivalue);
            return;
        } else {
            mantissa |= 1 << MANTISSA_BITS;
        }
        let low = (((mantissa as u64) << low_exp) as i64) & LOW_MANTISSA_MASK;
        let high = mantissa >> (LOW_MANTISSA_BITS - low_exp);
        if ivalue < 0 {
            self.chunk[high_exp] = self.chunk[high_exp].wrapping_sub(low);
            self.chunk[high_exp + 1] = self.chunk[high_exp + 1].wrapping_sub(high);
        } else {
            self.chunk[high_exp] = self.chunk[high_exp].wrapping_add(low);
            self.chunk[high_exp + 1] = self.chunk[high_exp + 1].wrapping_add(high);
        }
    }

    fn count_value(&mut self, value: f64) {
        self.size_count += 1;
        self.has_pos_number = self.has_pos_number || !value.is_sign_negative();
    }

    fn add(&mut self, value: f64) {
        self.count_value(value);
        if self.adds_until_propagate == 0 {
            self.carry_propagate();
        }
        self.add1_no_carry(value);
        self.adds_until_propagate -= 1;
    }

    /// Rounds the accumulated sum to a double.
    fn compute(&mut self) -> f64 {
        if self.nan != 0 {
            return f64::from_bits(self.nan as u64);
        }
        if self.inf != 0 {
            return f64::from_bits(self.inf as u64);
        }
        if self.size_count == 0 {
            return -0.0;
        }
        let i = self.carry_propagate();
        let mut ivalue = self.chunk[i];
        if i <= 1 {
            if ivalue == 0 {
                return if self.has_pos_number { 0.0 } else { -0.0 };
            }
            if i == 0 {
                let mut intv = ivalue.wrapping_abs() >> 1;
                if ivalue < 0 {
                    intv |= SIGN_MASK;
                }
                return f64::from_bits(intv as u64);
            }
            let intv = ivalue
                .wrapping_mul(1i64 << (LOW_MANTISSA_BITS - 1))
                .wrapping_add(self.chunk[0] >> 1);
            if intv < 0 {
                if intv > -(1i64 << MANTISSA_BITS) {
                    return f64::from_bits(((-intv) | SIGN_MASK) as u64);
                }
            } else if (intv as u64) < 1u64 << MANTISSA_BITS {
                return f64::from_bits(intv as u64);
            }
        }
        let fltv = ivalue as f64;
        let mut intv = fltv.to_bits() as i64;
        let mut e = (intv >> MANTISSA_BITS) & EXP_MASK;
        let mut more = 2 + MANTISSA_BITS + EXP_BIAS - e;
        ivalue = ivalue.wrapping_mul(1i64.wrapping_shl(more as u32));
        let mut j = i as i64 - 1;
        let mut lower = self.chunk[j as usize];
        if more >= LOW_MANTISSA_BITS {
            more -= LOW_MANTISSA_BITS;
            ivalue = ivalue.wrapping_add(lower.wrapping_shl(more as u32));
            j -= 1;
            lower = if j < 0 { 0 } else { self.chunk[j as usize] };
        }
        ivalue = ivalue.wrapping_add(lower >> (LOW_MANTISSA_BITS - more));
        lower &= (1i64 << (LOW_MANTISSA_BITS - more)) - 1;

        let mut round_away = false;
        if 0 <= ivalue {
            intv = 0;
            if ivalue & 2 == 0 {
                round_away = false;
            } else if ivalue & 1 != 0 || ivalue & 4 != 0 {
                round_away = true;
            } else {
                if lower == 0 {
                    while j > 0 {
                        j -= 1;
                        if self.chunk[j as usize] != 0 {
                            lower = 1;
                            break;
                        }
                    }
                }
                if lower != 0 {
                    round_away = true;
                }
            }
        } else {
            if (ivalue.wrapping_neg()) & (1i64 << (MANTISSA_BITS + 2)) == 0 {
                // An `int` in the host: bit 31 sign-extends.
                let pos = ((1i64 << (LOW_MANTISSA_BITS - 1 - more)) as i32) as i64;
                ivalue = ivalue.wrapping_mul(2);
                if lower & pos != 0 {
                    ivalue += 1;
                    lower &= !pos;
                }
                e -= 1;
            }
            intv = SIGN_MASK;
            ivalue = ivalue.wrapping_neg();
            if ivalue & 3 == 3 {
                round_away = true;
            }
            if lower == 0 {
                while j > 0 {
                    j -= 1;
                    if self.chunk[j as usize] != 0 {
                        lower = 1;
                        break;
                    }
                }
            }
            if lower == 0 {
                round_away = true;
            }
        }
        if round_away {
            ivalue = ivalue.wrapping_add(4);
            if ivalue & (1i64 << (MANTISSA_BITS + 3)) != 0 {
                ivalue >>= 1;
                e += 1;
            }
        }
        ivalue >>= 2;
        e += ((i as i64) << LOW_EXP_BITS) - EXP_BIAS - MANTISSA_BITS;
        if e >= EXP_MASK {
            intv |= EXP_MASK << MANTISSA_BITS;
            return f64::from_bits(intv as u64);
        }
        intv = intv.wrapping_add((e << MANTISSA_BITS).wrapping_add(ivalue & MANTISSA_MASK));
        f64::from_bits(intv as u64)
    }
}

struct LargeAccumulator {
    chunk: Vec<u64>,
    count: Vec<i16>,
    chunks_used: Vec<u64>,
    used_used: u64,
    sacc: SmallAccumulator,
}

impl LargeAccumulator {
    fn new() -> Self {
        LargeAccumulator {
            chunk: vec![0; LCHUNKS],
            count: vec![-1; LCHUNKS],
            chunks_used: vec![0; LCHUNKS / 64],
            used_used: 0,
            sacc: SmallAccumulator::new(),
        }
    }

    fn add_lchunk_to_small(&mut self, ix: usize) {
        let count = self.count[ix] as i64;
        if count >= 0 {
            if self.sacc.adds_until_propagate == 0 {
                self.sacc.carry_propagate();
            }
            let mut chunk = self.chunk[ix];
            if count > 0 {
                chunk = chunk.wrapping_add(((count * ix as i64) as u64) << MANTISSA_BITS);
            }
            let exp = ix as i64 & EXP_MASK;
            let mut low_exp = exp & LOW_EXP_MASK;
            let mut high_exp = (exp >> LOW_EXP_BITS) as usize;
            if exp == 0 {
                low_exp = 1;
                high_exp = 0;
            }
            let low_chunk = (chunk << low_exp) & LOW_MANTISSA_MASK as u64;
            let mut mid_chunk = chunk >> (LOW_MANTISSA_BITS - low_exp);
            if exp != 0 {
                mid_chunk = mid_chunk.wrapping_add(
                    (((1i64 << LCOUNT_BITS) - count) as u64)
                        << (MANTISSA_BITS - LOW_MANTISSA_BITS + low_exp),
                );
            }
            let high_chunk = mid_chunk >> LOW_MANTISSA_BITS;
            mid_chunk &= LOW_MANTISSA_MASK as u64;
            let s = &mut self.sacc.chunk;
            if ix & (1 << 11) != 0 {
                s[high_exp] = s[high_exp].wrapping_sub(low_chunk as i64);
                s[high_exp + 1] = s[high_exp + 1].wrapping_sub(mid_chunk as i64);
                s[high_exp + 2] = s[high_exp + 2].wrapping_sub(high_chunk as i64);
            } else {
                s[high_exp] = s[high_exp].wrapping_add(low_chunk as i64);
                s[high_exp + 1] = s[high_exp + 1].wrapping_add(mid_chunk as i64);
                s[high_exp + 2] = s[high_exp + 2].wrapping_add(high_chunk as i64);
            }
            self.sacc.adds_until_propagate -= 1;
        }
        self.chunk[ix] = 0;
        self.count[ix] = 1 << LCOUNT_BITS;
        self.chunks_used[ix >> 6] |= 1u64 << (ix & 0x3f);
        self.used_used |= 1u64 << (ix >> 6);
    }

    fn add(&mut self, value: f64) {
        let uintv = value.to_bits();
        let ix = (uintv >> MANTISSA_BITS) as usize;
        let count = self.count[ix] - 1;
        self.sacc.count_value(value);
        if count < 0 {
            if ix as i64 & EXP_MASK == EXP_MASK {
                self.sacc.add_inf_nan(uintv as i64);
            } else {
                self.add_lchunk_to_small(ix);
                self.count[ix] -= 1;
                self.chunk[ix] = self.chunk[ix].wrapping_add(uintv);
            }
        } else {
            self.count[ix] = count;
            self.chunk[ix] = self.chunk[ix].wrapping_add(uintv);
        }
    }

    fn transfer_to_small(&mut self) {
        let size = self.chunks_used.len();
        let mut p = 0usize;
        let mut uu = self.used_used;
        if uu & 0xffff_ffff == 0 {
            uu >>= 32;
            p += 32;
        }
        if uu & 0xffff == 0 {
            uu >>= 16;
            p += 16;
        }
        if uu & 0xff == 0 {
            p += 8;
        }
        loop {
            let mut u;
            loop {
                u = self.chunks_used[p];
                if u != 0 {
                    break;
                }
                p += 1;
                if p == size {
                    return;
                }
            }
            let mut ix = p << 6;
            if u & 0xffff_ffff == 0 {
                u >>= 32;
                ix += 32;
            }
            if u & 0xffff == 0 {
                u >>= 16;
                ix += 16;
            }
            if u & 0xff == 0 {
                u >>= 8;
                ix += 8;
            }
            loop {
                if self.count[ix] >= 0 {
                    self.add_lchunk_to_small(ix);
                }
                ix += 1;
                u >>= 1;
                if u == 0 {
                    break;
                }
            }
            p += 1;
            if p >= size {
                break;
            }
        }
    }

    fn compute(&mut self) -> f64 {
        self.transfer_to_small();
        let mut small = self.sacc.clone();
        small.compute()
    }
}

/// Math.sumPrecise over already-collected numbers, as the host computes it.
pub fn sum_precise(values: &[f64]) -> f64 {
    if values.len() > PRECISE_SUM_THRESHOLD {
        let mut sum = LargeAccumulator::new();
        for &v in values {
            sum.add(v);
        }
        return sum.compute();
    }
    let mut sum = SmallAccumulator::new();
    for &v in values {
        sum.add(v);
    }
    sum.compute()
}
