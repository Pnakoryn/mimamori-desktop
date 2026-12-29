//! Go's `sort.SliceStable` (`zsortfunc.go`: `stable`, `insertionSort`, `symMerge`,
//! `rotate`), step for step with Go's names.
#![allow(clippy::many_single_char_names)] // Go's names, kept to compare with its source

/// Go's `sort.SliceStable` (insertion sort of blocks of 20, then `symMerge`), step for
/// step: `hit_less` is not transitive across accepted and rejected hits of one group, so
/// only Go's own algorithm gives Go's order.
pub(super) fn go_stable_sort<T>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    let n = v.len();
    let lt = |v: &[T], i: usize, j: usize| less(&v[i], &v[j]);
    let insertion = |v: &mut [T], a: usize, b: usize| {
        for i in a + 1..b {
            let mut j = i;
            while j > a && lt(v, j, j - 1) {
                v.swap(j, j - 1);
                j -= 1;
            }
        }
    };
    let mut block = 20;
    let (mut a, mut b) = (0, block);
    while b <= n {
        insertion(v, a, b);
        a = b;
        b += block;
    }
    insertion(v, a, n);
    while block < n {
        a = 0;
        b = 2 * block;
        while b <= n {
            sym_merge(v, a, a + block, b, &lt);
            a = b;
            b += 2 * block;
        }
        let m = a + block;
        if m < n {
            sym_merge(v, a, m, n, &lt);
        }
        block *= 2;
    }
}

fn sym_merge<T>(
    v: &mut [T],
    a: usize,
    m: usize,
    b: usize,
    lt: &impl Fn(&[T], usize, usize) -> bool,
) {
    if m - a == 1 {
        let (mut i, mut j) = (m, b);
        while i < j {
            let h = usize::midpoint(i, j);
            if lt(v, h, a) {
                i = h + 1;
            } else {
                j = h;
            }
        }
        for k in a..i.saturating_sub(1) {
            v.swap(k, k + 1);
        }
        return;
    }
    if b - m == 1 {
        let (mut i, mut j) = (a, m);
        while i < j {
            let h = usize::midpoint(i, j);
            if lt(v, m, h) {
                j = h;
            } else {
                i = h + 1;
            }
        }
        let mut k = m;
        while k > i {
            v.swap(k, k - 1);
            k -= 1;
        }
        return;
    }
    let mid = usize::midpoint(a, b);
    let n = mid + m;
    let (mut start, mut r) = if m > mid { (n - b, mid) } else { (a, m) };
    let p = n - 1;
    while start < r {
        let c = usize::midpoint(start, r);
        if lt(v, p - c, c) {
            r = c;
        } else {
            start = c + 1;
        }
    }
    let end = n - start;
    if start < m && m < end {
        rotate(v, start, m, end);
    }
    if a < start && start < mid {
        sym_merge(v, a, start, mid, lt);
    }
    if mid < end && end < b {
        sym_merge(v, mid, end, b, lt);
    }
}

/// Go's `rotate`: swaps the blocks `a..m` and `m..b` with block swaps.
fn rotate<T>(v: &mut [T], a: usize, m: usize, b: usize) {
    let swap_range = |v: &mut [T], a: usize, b: usize, n: usize| {
        for i in 0..n {
            v.swap(a + i, b + i);
        }
    };
    let (mut i, mut j) = (m - a, b - m);
    while i != j {
        if i > j {
            swap_range(v, m - i, m, j);
            i -= j;
        } else {
            swap_range(v, m - i, m + j - i, i);
            j -= i;
        }
    }
    swap_range(v, m - i, m, i);
}
