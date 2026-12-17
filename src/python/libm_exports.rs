//! The C math functions MicroPython uses, from the `libm` crate.

macro_rules! export {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        $(
            #[unsafe(no_mangle)]
            extern "C" fn $name($($arg: $ty),*) -> $ret {
                libm::$name($($arg),*)
            }
        )*
    };
}

export! {
    sqrt(x: f64) -> f64;
    pow(x: f64, y: f64) -> f64;
    exp(x: f64) -> f64;
    expm1(x: f64) -> f64;
    log(x: f64) -> f64;
    log2(x: f64) -> f64;
    log10(x: f64) -> f64;
    log1p(x: f64) -> f64;
    sin(x: f64) -> f64;
    cos(x: f64) -> f64;
    tan(x: f64) -> f64;
    asin(x: f64) -> f64;
    acos(x: f64) -> f64;
    atan(x: f64) -> f64;
    atan2(y: f64, x: f64) -> f64;
    sinh(x: f64) -> f64;
    cosh(x: f64) -> f64;
    tanh(x: f64) -> f64;
    asinh(x: f64) -> f64;
    acosh(x: f64) -> f64;
    atanh(x: f64) -> f64;
    ceil(x: f64) -> f64;
    floor(x: f64) -> f64;
    trunc(x: f64) -> f64;
    round(x: f64) -> f64;
    rint(x: f64) -> f64;
    fabs(x: f64) -> f64;
    fmod(x: f64, y: f64) -> f64;
    copysign(x: f64, y: f64) -> f64;
    erf(x: f64) -> f64;
    erfc(x: f64) -> f64;
    tgamma(x: f64) -> f64;
    lgamma(x: f64) -> f64;
    ldexp(x: f64, n: i32) -> f64;
    nextafter(x: f64, y: f64) -> f64;
}

#[unsafe(no_mangle)]
extern "C" fn frexp(x: f64, exponent: *mut i32) -> f64 {
    let (mantissa, e) = libm::frexp(x);
    // Safety: MicroPython passes a valid pointer.
    unsafe { *exponent = e };
    mantissa
}

#[unsafe(no_mangle)]
extern "C" fn modf(x: f64, integer_part: *mut f64) -> f64 {
    let (fraction, integer) = libm::modf(x);
    // Safety: MicroPython passes a valid pointer.
    unsafe { *integer_part = integer };
    fraction
}

/// The same as `rint`: the default rounding mode is the only one used.
#[unsafe(no_mangle)]
extern "C" fn nearbyint(x: f64) -> f64 {
    libm::rint(x)
}
