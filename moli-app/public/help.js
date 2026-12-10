let lang = localStorage.getItem('moli_lang') || ((navigator.language || '').startsWith('ja') ? 'ja' : 'en');
function apply() {
  document.body.classList.toggle('en', lang === 'en');
  document.documentElement.lang = lang;
  const langBtn = document.getElementById('lang-btn');
  if (langBtn) langBtn.textContent = lang === 'ja' ? '🌐 English' : '🌐 日本語';
  const backLink = document.getElementById('back-link');
  if (backLink) backLink.textContent = lang === 'ja' ? '← アプリに戻る' : '← Back to App';
}
document.addEventListener('DOMContentLoaded', () => {
  const langBtn = document.getElementById('lang-btn');
  if (langBtn) {
    langBtn.addEventListener('click', () => {
      lang = lang === 'ja' ? 'en' : 'ja';
      localStorage.setItem('moli_lang', lang);
      apply();
    });
  }
  apply();
});
