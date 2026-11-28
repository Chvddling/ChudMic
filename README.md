#CHUDMIC

Nothing special, just lets you use your smartphone as micorphone.

### Building locally instead
- PC: install Rust from https://rustup.rs, then `cd pc && cargo build --release`. The result is `pc\target\release\chudmic.exe`.
- Android: open the `android` folder in Android Studio and choose Build → Build APK(s).

## Troubleshooting

| Problem | Fix |
|---|---|
| Phone doesn't see the PC | Allow the firewall prompt (Private network). Make sure the Wi-Fi is set as a *Private* network in Windows. Guest networks and "AP/client isolation" block devices from seeing each other. As a fallback, use **Scan QR** or **Enter IP**. |
| "No answer from PC" | Same as above. Also check that only one copy of the PC app is running. |
| Connected but no sound in Discord | Pick **CABLE Output** as the mic in Discord, and **CABLE Input** under "Send audio to:" in ChudMic. |
| Crackles | Move closer to the router, or use 5 GHz Wi-Fi. Phone hotspots and busy 2.4 GHz networks add jitter. |
| Audio stops when the screen is off | Settings → Apps → ChudMic → Battery → *Unrestricted* (needed on Xiaomi, Samsung and similar phones). |

