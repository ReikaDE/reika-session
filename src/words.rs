// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the session says to the user, in English or Japanese: its
//! notifications and its menus. Its log stays in English.

/// The language of the session's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Japanese,
}

/// What a keyring or wallet check found, for the words about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finding {
    /// GNOME Keyring's: not running, another program's, none made yet,
    /// locked.
    KeyringNotRunning,
    KeyringOther,
    KeyringMissing,
    KeyringLocked,
    /// KWallet's: the login did not unlock it, not running, another
    /// program's, closed, no answer, none made yet.
    WalletNoLogin,
    WalletNotRunning,
    WalletOther,
    WalletClosed,
    WalletUnknown,
    WalletMissing,
    /// With KWallet: an autostart entry, which cannot be given
    /// `--password-store=kwallet6`; a program not known to take it.
    AutostartKWallet,
    KWalletUnknownProgram,
}

impl Language {
    /// From locale variables, as gettext chooses: `LANGUAGE`'s list (unless
    /// the locale is C), then `LC_ALL`, `LC_MESSAGES`, `LANG`. The first
    /// language the session speaks wins; English when there is none.
    pub fn from(get: impl Fn(&str) -> Option<String>) -> Language {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|name| get(name).filter(|v| !v.is_empty()))
            .unwrap_or_default();
        let plain = locale.is_empty() || locale == "C" || locale == "POSIX" || locale.starts_with("C.");
        let list = if plain { None } else { get("LANGUAGE") };
        let wanted = list.iter().flat_map(|l| l.split(':')).chain([locale.as_str()]);
        for language in wanted {
            match language.split(['_', '.', '@']).next() {
                Some("ja") => return Language::Japanese,
                Some("en") => return Language::English,
                _ => {}
            }
        }
        Language::English
    }

    /// This process's.
    pub fn current() -> Language {
        Language::from(|name| std::env::var(name).ok())
    }

    /// Sentences one after the other: with a space in English, without in Japanese.
    pub fn join(self, sentences: &[&str]) -> String {
        sentences.join(self.pick(" ", ""))
    }

    /// The end of a sentence.
    pub fn full_stop(self) -> &'static str {
        self.pick(".", "。")
    }

    fn pick(self, english: &'static str, japanese: &'static str) -> &'static str {
        match self {
            Language::English => english,
            Language::Japanese => japanese,
        }
    }

    // The shell's crashes (`shell`).

    pub fn shell_stopped(self) -> &'static str {
        self.pick("The shell stopped", "シェルが停止しました")
    }

    pub fn shell_stopped_text(self) -> &'static str {
        self.pick(
            "It crashed several times in a row, so the panel and the launcher are gone \
             until the next login. The compositor's keys still work. To see why: \
             journalctl --user -u reika-shell",
            "何度も続けてクラッシュしたため、次にログインするまでパネルとランチャーは表示されません。\
             コンポジターのショートカットキーは引き続き使えます。原因を調べるには: \
             journalctl --user -u reika-shell",
        )
    }

    // The keyring and the wallet (`keyring`, `wallet`).

    pub fn finding(self, finding: Finding) -> &'static str {
        match finding {
            Finding::KeyringNotRunning => {
                self.pick("GNOME Keyring is not running.", "GNOME Keyring が動作していません。")
            }
            Finding::KeyringOther => self.pick(
                "Another program is used instead of GNOME Keyring.",
                "GNOME Keyring の代わりに別のプログラムが使われています。",
            ),
            Finding::KeyringMissing => self.pick(
                "There is no keyring yet. Log in with your password to make one.",
                "キーリングがまだありません。パスワードでログインすると作成されます。",
            ),
            Finding::KeyringLocked => self.pick("The keyring is locked.", "キーリングがロックされています。"),
            Finding::WalletNoLogin => self.pick(
                "The login screen did not unlock KWallet.",
                "ログイン画面で KWallet のロックが解除されませんでした。",
            ),
            Finding::WalletNotRunning => self.pick("KWallet is not running.", "KWallet が動作していません。"),
            Finding::WalletOther => self.pick(
                "Another program, such as GNOME Keyring, is used instead of KWallet.",
                "KWallet の代わりに、GNOME Keyring などの別のプログラムが使われています。",
            ),
            Finding::WalletClosed => self.pick("The wallet is closed.", "ウォレットが閉じています。"),
            Finding::WalletUnknown => self.pick("KWallet did not answer.", "KWallet から応答がありませんでした。"),
            Finding::WalletMissing => self.pick(
                "There is no wallet yet. Make one in Plasma first.",
                "ウォレットがまだありません。先に Plasma で作成してください。",
            ),
            Finding::AutostartKWallet => self.pick(
                "Passwords are kept in KWallet here: in Reika, start it from the menu.",
                "このシステムではパスワードを KWallet に保存しています。Reika ではメニューから起動してください。",
            ),
            Finding::KWalletUnknownProgram => self.pick(
                "Passwords are kept in KWallet here, and Reika does not know how to start this program with it.",
                "このシステムではパスワードを KWallet に保存していますが、Reika はこのプログラムを KWallet で起動する方法を知りません。",
            ),
        }
    }

    /// After the time is over, the prompt may stay until it is answered.
    pub fn keyring_prompt_stays(self, store: crate::bus::Store) -> &'static str {
        match store {
            crate::bus::Store::GnomeKeyring => self.pick(
                "Its password prompt may still be open: after unlocking, start the program again.",
                "パスワードの入力画面がまだ開いているかもしれません。ロックを解除してから、もう一度プログラムを起動してください。",
            ),
            crate::bus::Store::KWallet => self.pick(
                "Its password prompt may still be open: after opening the wallet, start the program again.",
                "パスワードの入力画面がまだ開いているかもしれません。ウォレットを開いてから、もう一度プログラムを起動してください。",
            ),
        }
    }

    pub fn keyring_advice(self) -> &'static str {
        self.pick(
            "It could lose its saved passwords and cookies.",
            "保存したパスワードや Cookie が失われるおそれがあります。",
        )
    }

    pub fn menu_entry_unclear(self) -> &'static str {
        self.pick(
            "Its menu entry has a command that Reika cannot check.",
            "メニュー項目のコマンドを Reika が確認できません。",
        )
    }

    pub fn autostart_entry_unclear(self) -> &'static str {
        self.pick(
            "Its autostart entry has a command that Reika cannot check.",
            "自動起動の項目のコマンドを Reika が確認できません。",
        )
    }

    pub fn not_started(self, name: &str) -> String {
        match self {
            Language::English => format!("{name} was not started"),
            // A space only after Latin letters.
            Language::Japanese if name.is_ascii() => format!("{name} を起動しませんでした"),
            Language::Japanese => format!("{name}を起動しませんでした"),
        }
    }

    /// A program's name when there is none.
    pub fn the_program(self) -> &'static str {
        self.pick("The program", "プログラム")
    }

    pub fn wallet_title(self) -> &'static str {
        self.pick(
            "Saved passwords may not be available",
            "保存したパスワードを使えない可能性があります",
        )
    }

    pub fn wallet_advice(self) -> &'static str {
        self.pick(
            "Do not start browsers or similar programs whose passwords are in KWallet: \
             they could lose them, and their cookies. If KWallet asks for your password, \
             do not cancel.",
            "パスワードを KWallet に保存しているブラウザーなどのプログラムは起動しないでください。\
             パスワードや Cookie が失われるおそれがあります。KWallet がパスワードを求めたら、\
             キャンセルしないでください。",
        )
    }

    // Logging out (`session`).

    pub fn logout_waits(self) -> &'static str {
        self.pick(
            "Logging out waits for these windows",
            "ログアウトは次のウィンドウを待っています",
        )
    }

    /// `names`: one window to a line.
    pub fn logout_waits_text(self, names: &str) -> String {
        match self {
            Language::English => format!("{names}\n\nAnswer or close them, or log out again to choose."),
            Language::Japanese => {
                format!(
                    "{names}\n\n応答するか閉じてください。どうするか選ぶには、もう一度ログアウトしてください。"
                )
            }
        }
    }

    pub fn logout_no_menu(self) -> &'static str {
        self.pick(
            "Logging out is waiting, and the menu did not open",
            "ログアウトを待っていますが、メニューを開けませんでした",
        )
    }

    pub fn logout_no_menu_text(self) -> &'static str {
        self.pick(
            "Run \"reika-session logout --now\" or \"reika-session logout --cancel\".",
            "「reika-session logout --now」か「reika-session logout --cancel」を実行してください。",
        )
    }

    /// The menu while logging out waits.
    pub fn logout_prompt(self) -> &'static str {
        self.pick("Log out: ", "ログアウト: ")
    }

    pub fn keep_waiting(self) -> &'static str {
        self.pick("Keep waiting", "このまま待つ")
    }

    pub fn cancel_logout(self) -> &'static str {
        self.pick("Cancel the logout", "ログアウトを取り消す")
    }

    pub fn log_out_anyway(self) -> &'static str {
        self.pick("Log out anyway", "それでもログアウトする")
    }

    // The power menu (`session power`), in the order it shows them.

    pub fn power_prompt(self) -> &'static str {
        self.pick("Power: ", "電源: ")
    }

    pub fn power_choices(self) -> [&'static str; 4] {
        match self {
            Language::English => ["Log out", "Suspend", "Restart", "Shut down"],
            Language::Japanese => ["ログアウト", "スリープ", "再起動", "シャットダウン"],
        }
    }

    /// The question after a choice of [`Self::power_choices`].
    pub fn power_question(self, choice: usize) -> &'static str {
        match (self, choice) {
            (Language::English, 0) => "Log out? ",
            (Language::English, 1) => "Suspend? ",
            (Language::English, 2) => "Restart? Programs are asked to close first. ",
            (Language::English, _) => "Shut down? Programs are asked to close first. ",
            (Language::Japanese, 0) => "ログアウトしますか? ",
            (Language::Japanese, 1) => "スリープしますか? ",
            (Language::Japanese, 2) => "再起動しますか? 先にプログラムに終了を求めます。 ",
            (Language::Japanese, _) => "シャットダウンしますか? 先にプログラムに終了を求めます。 ",
        }
    }

    pub fn power_yes(self, choice: usize) -> String {
        let name = self.power_choices()[choice.min(3)];
        match self {
            Language::English => format!("Yes, {}", name.to_lowercase()),
            Language::Japanese => format!("はい、{name}します"),
        }
    }

    pub fn no(self) -> &'static str {
        self.pick("No", "いいえ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(pairs: &[(&str, &str)]) -> Language {
        Language::from(|name| {
            pairs
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, v)| (*v).to_owned())
        })
    }

    #[test]
    fn the_language_is_chosen_as_gettext_chooses() {
        assert_eq!(from(&[]), Language::English);
        assert_eq!(from(&[("LANG", "ja_JP.UTF-8")]), Language::Japanese);
        assert_eq!(
            from(&[("LANG", "ja_JP.UTF-8"), ("LC_MESSAGES", "en_US.UTF-8")]),
            Language::English
        );
        assert_eq!(
            from(&[("LANG", "en_US.UTF-8"), ("LC_ALL", "ja_JP.UTF-8")]),
            Language::Japanese
        );
        // The list first, skipping what the session does not speak.
        assert_eq!(
            from(&[("LANG", "en_US.UTF-8"), ("LANGUAGE", "fr:ja")]),
            Language::Japanese
        );
        assert_eq!(
            from(&[("LANG", "ja_JP.UTF-8"), ("LANGUAGE", "de")]),
            Language::Japanese
        );
        // Not with the C locale, as gettext.
        assert_eq!(
            from(&[("LANG", "C.UTF-8"), ("LANGUAGE", "ja")]),
            Language::English
        );
        assert_eq!(from(&[("LANG", "fr_FR.UTF-8")]), Language::English);
    }

    #[test]
    fn every_power_choice_has_its_question() {
        for language in [Language::English, Language::Japanese] {
            let choices = language.power_choices();
            let questions: Vec<_> = (0..4).map(|i| language.power_question(i)).collect();
            assert_eq!(questions.len(), choices.len());
            assert!(questions.iter().all(|q| q.ends_with(' ')), "{questions:?}");
        }
        assert_eq!(Language::English.power_yes(3), "Yes, shut down");
        assert_eq!(Language::Japanese.power_yes(2), "はい、再起動します");
    }
}
