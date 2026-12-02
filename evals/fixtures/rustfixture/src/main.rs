use rustfixture::render;

fn main() {
    let values: Vec<i64> = std::env::args()
        .skip(1)
        .filter_map(|arg| arg.parse().ok())
        .collect();
    println!("{}", render(&values));
}
