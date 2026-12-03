# Business Model Canvas (BMC) & Go-to-Market Strategy — Coral Platform

เอกสารสรุปโมเดลธุรกิจ (**Open-Core + Mobile Ops & AI Sandbox**) สำหรับ **Coral Container Project (`v2.10.0+`)** ออกแบบบนฐานจุดแข็งทางวิศวกรรมที่วัดผลได้จริงของ Coral:

- **เร็วกว่า Docker 17.9×–26.8×** (`8.88 ms` P50) และกินแรม Idle เพียง **8.4 MB** (`x86_64` & `ARM64`)
- **All-in-One Rust Runtime**: OCI Rootless Multi-UID + WebAssembly WASI + Native `/dev/kvm` MicroVM AI Sandbox ในไบนารีเดียว
- **Enterprise Security Ready**: Default-Deny Seccomp-BPF Allowlist, Linux Landlock LSM, OCI `maskedPaths`/`readonlyPaths`, Ed25519 Image Signing, SPDX 2.3 SBOM, OSV.dev CVE Scanner, และ CIS Security Audit
- **Built-in Coral Mobile Companion (PWA)**: คุมคอนเทนเนอร์, ดู Logs, ตรวจ CIS/CVE และรับ Webhook Crash Alerts จากมือถือได้ทันทีโดยไม่เสียค่า App Store

---

## 1. Business Model Canvas (9 Blocks)

| องค์ประกอบ | รายละเอียด |
| :--- | :--- |
| **1. Customer Segments**<br>*(กลุ่มลูกค้า)* | 1. **Indie Dev & Homelab (B2C Prosumer)**: ผู้ดูแลเซิร์ฟเวอร์ส่วนตัว (Minecraft, Web, NAS, Raspberry Pi/ARM64) ที่ต้องการคุมระบบผ่านมือถือและรับแจ้งเตือนเมื่อคอนเทนเนอร์ล่ม<br>2. **Startup & SME Dev Teams (B2B)**: ทีมขนาด 10–250 คนที่ต้องการทดแทน Docker Desktop (ลดค่าลิขสิทธิ์และกินแรมน้อยลง)<br>3. **AI Startups & Enterprise (High-Ticket B2B)**: องค์กรที่ต้องการ Sandbox รันโค้ดจาก AI Agent (KVM MicroVM / Landlock) พร้อมรายงาน CIS / SBOM / CVE สำหรับ Compliance |
| **2. Value Propositions**<br>*(คุณค่าที่ส่งมอบ)* | • **17.9× Faster Startup & 8.4 MB RAM**: บูตคอนเทนเนอร์ระดับมิลลิวินาที ทำงานลื่นบนเครื่องสเปกต่ำและ ARM64 Edge<br>• **Zero-Config Security & Compliance**: ปลอดภัยตั้งแต่ค่าเริ่มต้น + สแกน CVE + ตรวจ CIS Audit ในคลิกเดียว<br>• **Mobile-First Remote Ops**: เปิดหน้า PWA จากมือถือ iOS/Android สแกน QR จาก CLI/Desktop เพื่อคุมทุกคอนเทนเนอร์ + แจ้งเตือน Webhook/Push<br>• **Built-in AI Sandbox**: แยกโค้ดไม่น่าเชื่อถือด้วย `/dev/kvm` MicroVM หรือ Wasm โดยไม่ต้องติดตั้ง QEMU/Firecracker |
| **3. Channels**<br>*(ช่องทางเข้าถึง)* | • **Product-Led Growth (PLG)**: GitHub Open-Source, GitHub Releases (`.deb`, `.tar.gz`, Desktop installers), เว็บ Docs (`seashyne.github.io`)<br>• **Community Launches**: Hacker News, Reddit (`r/selfhosted`, `r/rust`, `r/devops`, `r/docker`), Product Hunt, วิดีโอเทียบ Benchmark vs Docker<br>• **B2B Direct & Partner**: นำเสนอผ่าน AI Agent Frameworks และบริษัท SI/DevOps |
| **4. Customer Relationships**<br>*(ความสัมพันธ์กับลูกค้า)* | • **Community (Free)**: GitHub Discussions / Issues / Discord (Self-service)<br>• **Pro & Team**: Self-serve Portal จัดการ License Key, Billing, Relay Tunnel และ Fleet<br>• **Enterprise**: Dedicated Support Channel, SLA และออกแบบ Security Policy เฉพาะองค์กร |
| **5. Revenue Streams**<br>*(แหล่งรายได้)* | โมเดล **Open-Core Subscription** (ดูตารางราคาด้านล่าง):<br>• `Community` (ฟรี, Apache-2.0)<br>• `Coral Pro` (\$5–\$9/เดือน หรือ \$49/ปี)<br>• `Coral Team` (\$15/คน/เดือน)<br>• `Coral Enterprise / AI Sandbox` (\$99+/โหนด/เดือน หรือสัญญารายปี) |
| **6. Key Resources**<br>*(ทรัพยากรหลัก)* | • Rust 10-Crate Runtime Engine + Coral Desktop (8 ภาษา) + Built-in Coral Mobile PWA<br>• ชุด Benchmark & E2E Security Test Suite ที่ตรวจสอบซ้ำได้จริง<br>• แบรนด์ Open-Source และฐานผู้ใช้งานบน GitHub |
| **7. Key Activities**<br>*(กิจกรรมหลัก)* | • พัฒนา Core Runtime, Security/Compliance, และ AI Sandbox ให้เสถียรระดับ Production<br>• พัฒนา **Coral Cloud Relay & Control Plane** (Encrypted Remote Tunnel + Push Alerts + Multi-Node Fleet)<br>• สร้าง Content การตลาดเชิงเทคนิค (Benchmark, Case Study, AI Sandbox Demo) |
| **8. Key Partnerships**<br>*(พันธมิตรหลัก)* | • โครงการ AI Agent Frameworks (LangChain, CrewAI, OpenHands) ที่ต้องการ Sandbox ความเร็วสูง<br>• ผู้ให้บริการ VPS / Edge ARM64 (Hetzner, DigitalOcean, Raspberry Pi / Mini PC)<br>• บริษัท DevOps Consultancy / System Integrator (SI) |
| **9. Cost Structure**<br>*(โครงสร้างต้นทุน)* | • **Infra ต่ำมาก**: Control Plane & Relay Server เขียนด้วย Rust เริ่มต้น ~\$20–\$50/เดือน<br>• **Code Signing**: Apple Developer (\$99/ปี), Windows Code Signing Cert, Google Play (\$25 ครั้งเดียวในเฟส 2)<br>• **R&D & Marketing**: เวลาพัฒนาและการสร้าง Community |

---

## 2. แพ็กเกจราคา (Open-Core Tiering)

| ความสามารถ | Community (Free) | Coral Pro (\$7/เดือน) | Coral Team (\$15/คน/เดือน) | Enterprise (Custom) |
| :--- | :---: | :---: | :---: | :---: |
| `coral` CLI + `coral-daemon` + Docker API (`docker.sock`) | ✅ | ✅ | ✅ | ✅ |
| Coral Desktop (8 ภาษา) + Built-in Mobile PWA (LAN / Tailscale) | ✅ (1 โฮสต์) | ✅ (สูงสุด 10 โฮสต์) | ✅ (ไม่จำกัด) | ✅ (ไม่จำกัด) |
| Webhook Crash Alerts (`--alert-webhook`) | ✅ | ✅ | ✅ | ✅ |
| **Encrypted Cloud Relay Tunnel** (คุมผ่าน 4G/5G ไม่ต้องเปิดพอร์ต) | — | ✅ | ✅ | ✅ |
| **Mobile Native Push Alerts** (Container Down / Critical CVE) | — | ✅ | ✅ | ✅ |
| **RBAC + SSO/OIDC + Policy Enforcement** (ห้าม `--privileged` / บล็อก CVE) | — | — | ✅ | ✅ |
| **KVM AI Sandbox Fleet API + Offline Air-Gapped CVE DB + CIS PDF Report** | — | — | — | ✅ |

---

## 3. แผนโรดแมปจาก `v2.10.0` สู่รายได้จริง

1. **เฟส 1 — Validation (`v2.10.0`, ต้นทุน \$0)**:
   - ฝัง **Coral Mobile PWA** (`coral-daemon --web-listen`) + **QR Code Pairing** (`coral web qr`) + **Webhook Crash Alerts** (`--alert-webhook`) ไว้ในไบนารีเดียว เปิดให้ใช้ฟรีบน LAN / Tailscale เพื่อสร้างฐานผู้ใช้และเก็บ Feedback
2. **เฟส 2 — Monetization (`v3.0`)**:
   - เปิด **Coral Cloud Relay** (Zero-config Encrypted Tunnel ด้วย Rust) + ระบบ Multi-Node Fleet + License Key Server สำหรับแพ็กเกจ **Coral Pro**
3. **เฟส 3 — Mobile Native & Enterprise (`v3.1+`)**:
   - ออกแอปมือถือ **Coral Mobile** (Android `.apk` / iOS ด้วย Tauri v2) พร้อม Biometric Lock + Native Push Notifications สำหรับผู้ใช้ Pro/Team/Enterprise
