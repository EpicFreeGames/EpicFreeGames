fn main() {
    topcoat::tailwind::BuildConfig::new()
        .executable("tailwindcss")
        .input("tailwind.css")
        .cwd("src")
        .render()
        .unwrap();
}
