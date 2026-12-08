# FDE Server

FDE Server 是 FDE Recorder 桌面軟體的後端，整個服務就是**一個程式檔**（Rust 編寫、內建 SQLite 與後台網頁，不需要 Node 或另外的網頁伺服器）。

- **管理後台**：用瀏覽器開，看每台電腦的狀態、告警、上傳量、遠端設定、事件紀錄，並管理公司帳號與 Key。
- **上傳資料保留天數**：預設 180 天（可改 30／90／365 天或永久），每天 03:00 自動刪除過期的資料；**硬碟快滿時告警**（只給平台管理員看）。
- **以 IP 連線**：不需要網域。伺服器自己產生一張自簽憑證，**憑證指紋已經寫在每一組連線碼裡**，軟體只信任這張憑證。
- 連線碼格式：`fde://<IP>:<埠>/k/<Key>?fp=<憑證指紋>`

## 需求

- Ubuntu 22.04 / 24.04（x86_64 或 ARM64）；方法 B 只需要 Docker 與 Docker Compose v2（Ubuntu 可用 `sudo apt-get install -y docker.io docker-compose-v2`，或依 Docker 官方文件安裝）
- 一個固定的 IP（在 NAT 後面請使用對外的公開 IP，並做好埠轉發）
- 防火牆／雲端安全群組開放 **TCP 443**（可改，見常見問題）

## 先選一種安裝方式

**建議用 A。** 每個新版本只保證、只測試 A；B 和 C 在 v0.0.1 測過，之後的版本不再逐一測試。

| 方式 | 適合 | 測試狀態 |
|---|---|---|
| [A. 一行指令](#a-一行指令) | 一般情況，最快 | 每個版本都測 |
| [B. Docker Compose](#b-docker-compose) | 機器上已經在用 Docker | 只在 v0.0.1 測過 |
| [C. 手動 + systemd](#c-手動--systemd) | 想知道每一步在做什麼，或不能執行遠端腳本 | 只在 v0.0.1 測過 |

---

## A. 一行指令

### 1. 安裝

```bash
curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash
```

腳本會自動：判斷 CPU 架構 → 從 GitHub Release 下載程式並驗證 SHA-256 → 建立 `fde-server` 系統使用者與目錄 → 寫入設定 → 安裝並啟動 systemd 服務 → 建立第一個管理員。

IP 預設自動偵測；在 NAT 或雲端主機（只有內網位址）請自己指定公開 IP：

```bash
curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash -s -- --ip 203.0.113.10
```

其他選項：`--port 8443`（預設 443）、`--version v0.0.1`（預設最新版）、`--admin-user NAME`（預設 `admin`）、`-y`（不詢問）。

### 2. 建立第一個管理員

安裝時**已自動建立**，結束時畫面會印出後台網址、帳號、**一次性密碼**（只顯示這一次，請當場抄下）與憑證指紋。

之後要再新增平台管理員或重設密碼：

```bash
sudo -u fde-server fde-server admin create --username m2
sudo -u fde-server fde-server admin reset-password --username admin
sudo -u fde-server fde-server admin list
```

### 3. 升級

同一行指令再執行一次即可：換新程式、保留設定與資料、重新啟動，結束時不會再顯示密碼。指定版本請加 `--version vX.Y.Z`。

### 4. 解除安裝

```bash
# 保留資料與設定（之後重新安裝會沿用）
curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash -s -- --uninstall

# 連資料一起刪除（/var/lib/fde-server、/etc/fde-server、fde-server 使用者；無法復原）
curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash -s -- --uninstall --purge
```

---

## B. Docker Compose

> 未在每個版本測試（只在 v0.0.1 測過）；有問題請改用 A。

映像檔在 `ghcr.io/mgitclau/fde-server`（x86 與 ARM 都有）。容器內部用 8443，對外埠由 `FDE_PORT` 決定（預設 443）。

> 下面的 `docker` 指令沒有加 `sudo`：一般帳號請先執行 `sudo usermod -aG docker $USER` 並重新登入，或在每個 `docker` 指令前自己加 `sudo`。

### 1. 安裝

```bash
mkdir fde-server && cd fde-server
curl -fsSLO https://raw.githubusercontent.com/mgitclau/fde-server/main/docker-compose.yml
echo "FDE_PUBLIC_IP=203.0.113.10" > .env      # 換成你的公開 IP；要改埠再加一行 FDE_PORT=8443
docker compose up -d
```

> `FDE_PUBLIC_IP` 寫在 `.env`，之後每一個 `docker compose` 指令才不用重複輸入。

### 2. 建立第一個管理員

```bash
docker compose exec fde-server /fde-server admin create --username admin
docker compose exec fde-server /fde-server info
```

第一個指令會印出**一次性密碼**（只顯示這一次，第一次登入必須更改）；第二個指令印出後台網址與憑證指紋。

### 3. 升級

```bash
docker compose pull
docker compose up -d
```

資料放在具名 volume `fde-data`，升級不會動到。

### 4. 解除安裝

```bash
docker compose down        # 停止並移除容器，資料保留在 volume
docker compose down -v     # 連資料一起刪除（無法復原）
```

---

## C. 手動 + systemd

> 未在每個版本測試（只在 v0.0.1 測過）；步驟跟 A 的 install.sh 做的事一樣。

### 1. 安裝

```bash
# 1) 下載程式與校驗檔（ARM64 請把 x86_64 換成 aarch64）
ARCH=x86_64
BASE=https://github.com/mgitclau/fde-server/releases/latest/download
curl -fsSLO "$BASE/fde-server-linux-$ARCH"
curl -fsSLO "$BASE/SHA256SUMS"
grep " fde-server-linux-$ARCH\$" SHA256SUMS | sha256sum -c -

# 2) 放到 /usr/local/bin
sudo install -m 0755 "fde-server-linux-$ARCH" /usr/local/bin/fde-server

# 3) 建立使用者與目錄
sudo groupadd --system fde-server
sudo useradd --system --gid fde-server --home-dir /var/lib/fde-server --no-create-home --shell /usr/sbin/nologin fde-server
sudo install -d -o root       -g fde-server -m 0750 /etc/fde-server
sudo install -d -o fde-server -g fde-server -m 0750 /var/lib/fde-server

# 4) 寫設定檔（換成你的公開 IP）
sudo tee /etc/fde-server/config.toml >/dev/null <<'EOF'
public_ip = "203.0.113.10"
port      = 443
data_dir  = "/var/lib/fde-server"
EOF
sudo chown root:fde-server /etc/fde-server/config.toml
sudo chmod 0640 /etc/fde-server/config.toml

# 5) 安裝並啟動服務
sudo curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/deploy/fde-server.service \
  -o /etc/systemd/system/fde-server.service
sudo systemctl daemon-reload
sudo systemctl enable --now fde-server
```

### 2. 建立第一個管理員

```bash
sudo -u fde-server fde-server admin create --username admin
sudo -u fde-server fde-server info
```

會印出**一次性密碼**（只顯示這一次，第一次登入必須更改）、後台網址與憑證指紋。

### 3. 升級

```bash
# 依第 1 步下載並驗證新版後：
sudo systemctl stop fde-server
sudo install -m 0755 "fde-server-linux-$ARCH" /usr/local/bin/fde-server
sudo systemctl start fde-server
```

設定與資料不用動。

### 4. 解除安裝

```bash
# 保留資料與設定
sudo systemctl disable --now fde-server
sudo rm -f /etc/systemd/system/fde-server.service /usr/local/bin/fde-server
sudo systemctl daemon-reload

# 連資料一起刪除（無法復原）：再執行
sudo rm -rf /var/lib/fde-server /etc/fde-server
sudo userdel fde-server
```

---

## 備份

要備份的是**資料目錄**（資料庫、憑證、上傳檔）與設定檔。先停服務再打包，才不會備到寫到一半的資料庫。

**方法 A / C：**

```bash
sudo systemctl stop fde-server
sudo tar czf "fde-backup-$(date +%F).tgz" /var/lib/fde-server /etc/fde-server
sudo chmod 600 fde-backup-*.tgz            # 裡面有憑證私鑰，只讓擁有者讀
sudo systemctl start fde-server
```

還原：停服務 → `sudo tar xzf fde-backup-XXXX.tgz -C /` → 啟動服務。

**方法 B（Docker）：**

```bash
docker compose stop
docker volume ls | grep fde-data          # 找出 volume 名稱，通常是 <資料夾名>_fde-data
docker run --rm -v <volume 名稱>:/data -v "$PWD":/backup busybox \
  tar czf /backup/fde-backup.tgz -C /data .
sudo chmod 600 fde-backup.tgz              # 裡面有憑證私鑰，只讓擁有者讀
docker compose start
```

還原：把檔案解回空的 volume，再執行 `chown -R 10001:10001 /data`（同樣用 busybox 容器）。

備份檔裡有憑證私鑰，請妥善保管。

## 首次登入

1. 用瀏覽器開後台網址（`https://<IP>`，埠不是 443 時要加 `:埠`）。
2. 瀏覽器會警告「連線不安全」，這是因為使用自簽憑證，不是被攻擊。確認網址的 IP 是自己的伺服器後，選「進階」→「繼續前往」。
3. 用安裝時印出的帳號與一次性密碼登入，系統會要求**立刻改成自己的密碼**（至少 8 個字元）。

## 伺服器資訊與憑證指紋

後台的「伺服器資訊」頁會顯示版本、網址與憑證指紋。也可以用指令查：

```bash
sudo -u fde-server fde-server info                         # 方法 A / C
docker compose exec fde-server /fde-server info            # 方法 B
```

加上 `--json` 可得到機器可讀的格式。連線碼裡的 `fp=` 就是這個指紋（SHA-256 前 16 位元組的 base32）。

## 常見問題

**服務起不來／埠被占用**
查看紀錄：`journalctl -u fde-server -n 50`（Docker：`docker compose logs`）。看是誰占用 443：`sudo ss -ltnp | grep ':443'`。要換埠就改設定檔的 `port`（方法 B 改 `.env` 的 `FDE_PORT`）後重啟，並記得改防火牆。已簽發的連線碼含有埠號，換埠後要重發。

**連得到後台，軟體卻連不上**
通常是防火牆或雲端安全群組沒開 TCP 埠。Ubuntu 的 ufw：`sudo ufw allow 443/tcp`。

**IP 換了**
- 方法 A / C：編輯 `/etc/fde-server/config.toml` 的 `public_ip`，再 `sudo systemctl restart fde-server`。
- 方法 B：改 `.env` 的 `FDE_PUBLIC_IP`，再 `docker compose up -d`。

不需要重新產生憑證。但**連線碼裡寫的是舊 IP，換 IP 後舊連線碼全部失效**，要在後台重新產生並交給使用者（未使用的 Key 可「重新產生」；已綁定的先「解綁」再重新產生）。

**千萬不要刪 `tls/` 資料夾**
憑證（`/var/lib/fde-server/tls/`，Docker 是 volume 裡的 `tls/`）刪掉後會產生新憑證，指紋就變了，**所有電腦都要用新連線碼重新連線**。備份與搬家時請連 `tls/` 一起帶走。

**上傳資料保留多久？**
預設 180 天，按每包資料的「記錄日期」算，全部公司都一樣。平台管理員可以在後台「伺服器資訊」改成 30／90／180／365 天或「永久」。每天 03:00（後台時區）自動刪除超過保留期的資料（檔案和紀錄一起刪，無法復原），事件紀錄會留下一筆：刪了幾包、多少 GB、現在最早的資料是哪一天。改短天數不會立刻刪除，下一次 03:00 的清理才會刪。下載已刪除的那一天時，後台會顯示「已超過保留期，已刪除」。

**硬碟快滿了**
剩下的空間少於 20 GB 或硬碟的 10%（取較大者）時，後台「告警」會出現「伺服器硬碟空間不足」（只有平台管理員看得到），「伺服器資訊」頁也會標出來；空間回到警戒線以上時自動結束。處理方式：縮短「上傳資料保留」天數，或加大硬碟。空間真的用完時，伺服器會拒收上傳，資料先留在員工電腦上（積壓量會上升），空間夠了再自動補傳。

**忘記管理員密碼**
`sudo -u fde-server fde-server admin reset-password --username admin`（Docker：`docker compose exec fde-server /fde-server admin reset-password --username admin`）。

**想把資料放到別的目錄（方法 A / C）**
改設定檔的 `data_dir`，並把 `/etc/systemd/system/fde-server.service` 裡的 `ReadWritePaths=` 改成同一個路徑，再 `sudo systemctl daemon-reload && sudo systemctl restart fde-server`。注意目錄擁有者要是 `fde-server`。
