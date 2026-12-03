# Code Signing & Notarization (Coral Desktop)

ขอบเขต: เอกสารนี้ครอบคลุมแค่ **Coral Desktop** (`desktop/`) ซึ่งเป็น Tauri app ที่แจกเป็น `.dmg`, `.msi`, `.exe`
ตัว `coral` / `coral-daemon` เป็นไบนารี Linux (`.deb`, `.tar.gz`) จึงไม่มีแนวคิด Authenticode/notarization —
ความถูกต้องของไฟล์ตรวจด้วย `SHA256SUMS.txt` ที่ `publish-release` สร้างอยู่แล้ว

## พฤติกรรมของ CI

ทั้ง `.github/workflows/desktop.yml` และ `release.yml` จะ sign **เฉพาะเมื่อมี secret**:

| Secret | ใช้กับ | ถ้าไม่ตั้ง |
| --- | --- | --- |
| `APPLE_CERTIFICATE` | macOS | build ผ่าน แต่ `.dmg` ไม่ sign/ไม่ notarize (Gatekeeper ขึ้น "is damaged") |
| `APPLE_CERTIFICATE_PASSWORD` | macOS | — |
| `APPLE_SIGNING_IDENTITY` | macOS | — |
| `APPLE_ID` / `APPLE_PASSWORD` / `APPLE_TEAM_ID` | macOS notarization | sign ได้แต่ไม่ notarize |
| `WINDOWS_CERTIFICATE` | Windows | build ผ่าน แต่ `.msi`/`.exe` ไม่ sign (SmartScreen เตือน) |
| `WINDOWS_CERTIFICATE_PASSWORD` | Windows | — |

ถ้าไม่มี secret step จะเขียน `::notice::` ลง summary แล้วข้ามไป ไม่ทำให้ pipeline แดง

## macOS

1. สมัคร Apple Developer Program (99 USD/ปี) และสร้าง certificate ประเภท **Developer ID Application**
2. export เป็น `.p12` (ต้องมี private key) แล้วแปลงเป็น base64:

```bash
base64 -i DeveloperID.p12 | tr -d '\n' > apple-cert.b64
gh secret set APPLE_CERTIFICATE < apple-cert.b64
gh secret set APPLE_CERTIFICATE_PASSWORD --body 'P12_PASSWORD'
gh secret set APPLE_SIGNING_IDENTITY --body 'Developer ID Application: Your Name (TEAMID)'
gh secret set APPLE_TEAM_ID --body 'TEAMID'
gh secret set APPLE_ID --body 'you@example.com'
gh secret set APPLE_PASSWORD --body 'APP_SPECIFIC_PASSWORD'   # ไม่ใช่รหัส Apple ID
```

Tauri จะ import certificate เข้า keychain ของ runner, sign ด้วย hardened runtime, ส่ง `notarytool` และ staple ให้
หลัง build CI ตรวจซ้ำด้วย `codesign --verify --deep --strict`, `spctl -a -t exec` และ `xcrun stapler validate`

ตรวจในเครื่องก่อนอัปโหลด:

```bash
codesign --verify --deep --strict --verbose=2 "Coral Desktop.app"
spctl -a -vvv -t exec "Coral Desktop.app"
xcrun stapler validate "Coral Desktop.app"
```

## Windows

1. ซื้อ OV/EV code signing certificate (EV ผ่าน SmartScreen ทันที, OV ต้องสะสม reputation)
2. export เป็น `.pfx` แล้ว:

```bash
base64 -w0 cert.pfx > win-cert.b64
gh secret set WINDOWS_CERTIFICATE < win-cert.b64
gh secret set WINDOWS_CERTIFICATE_PASSWORD --body 'PFX_PASSWORD'
```

CI จะ import pfx เข้า `Cert:\CurrentUser\My` แล้วเรียก `signtool sign /fd SHA256 /td SHA256 /tr http://timestamp.digicert.com`
พร้อม `signtool verify /pa` กับทุก `.msi`/`.exe` ใต้ `bundle/`

ข้อจำกัด: การ sign เกิด**หลัง** Tauri bundle เสร็จ จึงลงลายเซ็นที่ตัว installer (สิ่งที่ SmartScreen ตรวจ) —
ไบนารี `coral-desktop.exe` ที่ฝังอยู่ใน installer จะยังไม่ถูก sign
ถ้าต้องการให้ sign ทุกไฟล์ ให้ย้ายไปใช้ `bundle.windows.signCommand` ใน `desktop/src-tauri/tauri.conf.json`
ชี้ไปสคริปต์ที่เรียก `signtool` (และ no-op เมื่อไม่มี cert)

ทางเลือกที่ไม่ต้องถือ pfx เอง: **Azure Trusted Signing** (~10 USD/เดือน) แล้วเปลี่ยน step เป็น `azure/trusted-signing-action`

ตรวจในเครื่อง:

```powershell
signtool verify /pa /v "Coral Desktop_2.11.0_x64_en-US.msi"
Get-AuthenticodeSignature "Coral Desktop_2.11.0_x64-setup.exe" | Format-List
```

## ลำดับที่ต้องระวัง

- macOS: ต้อง configure env **ก่อน** `tauri-action` (step `Configure macOS code signing` เขียนลง `$GITHUB_ENV`)
- Windows: ต้อง sign **ก่อน** step `Collect flat Windows installers` ไม่งั้น artifact ที่อัปโหลดจะเป็นไฟล์ก่อน sign
- PR จาก fork จะไม่มี secret → ได้ build แบบ unsigned ตามปกติ
