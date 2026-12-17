# How to Get Your Deezer ARL

`deezrs` signs in using your Deezer `arl` session cookie — you never enter your Deezer password into the app.

> **Keep your ARL private.** It grants access to your Deezer session, just like a password. Never commit or share it.

---

## Chrome / Edge / Brave / Arc

1. Open [deezer.com](https://www.deezer.com) and sign in to your account.
2. Open Developer Tools (`F12`, or `Cmd + Option + I` on macOS / `Ctrl + Shift + I` on Windows & Linux).
3. Go to the **Application** tab.
4. In the left sidebar, expand **Cookies** and click `https://www.deezer.com`.
5. Find the cookie named **`arl`** and copy its **Value** (a long ~192-character hex string).

## Firefox

1. Open [deezer.com](https://www.deezer.com) and sign in.
2. Open Developer Tools (`F12`, or `Cmd + Option + I` on macOS / `Ctrl + Shift + I` on Windows & Linux).
3. Go to the **Storage** tab.
4. Expand **Cookies** → `https://www.deezer.com`.
5. Click **`arl`** and copy its **Value**.

## Safari (macOS)

1. Enable **Develop** menu in **Safari → Settings → Advanced → Show features for web developers**.
2. Open [deezer.com](https://www.deezer.com) and sign in.
3. Open **Develop → Show Web Inspector** (`Cmd + Option + I`).
4. Go to **Storage → Cookies → `www.deezer.com`**.
5. Find **`arl`** and copy its **Value**.

---

## Using the ARL in `deezrs`

- **In the app:** Paste the ARL into the **deezrs** login screen (or **Settings**) and press Enter.
- **Storage:** Your ARL is stored locally in a private `arl.txt` file (only readable by your user account, never inside `config.json`).
- **Environment variable:** You can also pass it via `DEEZER_ARL`:
  ```bash
  DEEZER_ARL="your_arl_here" deezrs
  ```
- **Expired ARL:** If playback or login stops working after a few months, grab a fresh `arl` cookie from [deezer.com](https://www.deezer.com) and update it in **Settings**.
