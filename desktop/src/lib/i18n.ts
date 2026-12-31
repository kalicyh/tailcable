import type { DoctorReport, HostOs, Locale, UsbDeviceSummary } from "./types";

const ZH = {
  // Top bar & Node status
  "topbar.online": "在线",
  "topbar.needsLogin": "等待登录",
  "topbar.offline": "未入网",
  "topbar.starting": "正在启动...",
  "topbar.startNode": "启动节点",
  "topbar.stopNode": "停止节点",
  "topbar.openLogin": "前往授权登录",
  "topbar.soloHint": "本机独立视图 · 等待另一台电脑入网",
  "topbar.refresh": "刷新设备与网络状态",
  "topbar.doctor": "支持矩阵",
  "topbar.settings": "设置",
  "topbar.winMinimize": "最小化",
  "topbar.winMaximize": "最大化",
  "topbar.winRestore": "还原窗口",
  "topbar.winClose": "关闭",
  "topbar.peerCount": "{count} 台在线",
  "topbar.peerOfflineTag": "离线",

  // Auth banner
  "auth.bannerTitle": "需要在浏览器完成 Tailscale / Headscale 授权登录",
  "auth.bannerAction": "打开登录页面",
  "auth.bannerCopy": "复制链接",

  // Spatial canvas
  "canvas.localTag": "本机",
  "canvas.localOfflineSub": "未入网 · 仅本地可见",
  "canvas.localOnlineSub": "{ip} · 本机",
  "canvas.remoteOnlineSub": "{ip} · 在线",
  "canvas.remoteOfflineSub": "离线 · 无法连接",
  "canvas.remoteOfflineTitle": "对方当前不在线或不在同一局域网",
  "canvas.remoteOfflineSubHint": "请确认对方已打开 TailCable 并连接到同一 Wi-Fi / 局域网，或移除此旧配对",
  "canvas.removePairedDevice": "移除此配对设备",
  "canvas.peerPortalTitle": "等待配对电脑",
  "canvas.peerPortalSub": "在另一台电脑启动 TailCable 并登录同一账号，即自动出现在这里",
  "canvas.peerPortalStartHint": "先在左上角启动本机节点，即可自动发现局域网与异地设备",
  "canvas.noLocalUsbTitle": "暂未检测到 USB 设备",
  "canvas.noLocalUsbSub": "插入手机、开发板或调试器后，将自动生长在下方树状分支中",
  "canvas.noRemoteUsbTitle": "对方暂未共享设备",
  "canvas.noRemoteUsbSub": "在 {peer} 上将设备拖过来，或把左侧本机设备拖到此处共享给它",
  "canvas.loadingRemote": "正在探测远端共享设备...",
  "canvas.dragHintShare": "拖到对方电脑以共享",
  "canvas.dragHintAttach": "拖到本机以接入",
  "canvas.dropToShare": "松手交给 {peer} 使用",
  "canvas.dropToUnshare": "松手收回本机",
  "canvas.dropToAttach": "松手接入本机 · 防断连",
  "canvas.dropToDetach": "松手断开连接",
  "canvas.dropBlockedOffline": "请先启动本机节点并配对在线电脑",
  "canvas.badgeFromLocal": "来自本机 · 物理口锁定",
  "canvas.badgeAttachedLocal": "远程接入 · 防断连",
  "canvas.badgeAdbFastpath": "ADB 原生直通 · {addr}",
  "canvas.badgeStorageFastpath": "U 盘直挂 · {volume}",
  "canvas.badgeStorageReady": "U 盘快通路 · 已就绪",
  "canvas.badgeStorageNfsFastpath": "{volume} · NFSv3 极速直挂",
  "canvas.badgeStorageNfsReady": "NFSv3 极速直挂 · 已就绪",
  "canvas.badgeRemoteStorageHint": "文件级直挂",
  "canvas.badgeReenumerating": "模式切换重连中...",
  "canvas.badgeSharedAny": "已共享 · 等待接入",
  "canvas.tunnelLanDirect": "局域网直连",
  "canvas.tunnelDirect": "P2P 直连",
  "canvas.tunnelDerp": "DERP 中继 · {region} · 刷机偏慢",
  "canvas.tunnelPending": "加密隧道就绪",
  "canvas.tunnelOffline": "未连接",
  "canvas.derpTooltip": "当前经过中继节点转发，大镜像刷机可能较慢或超时，建议检查双方 NAT 环境以建立直连。",
  "canvas.dragTipFooter": "拖拽设备图标即可跨电脑共享或接入 · 单击查看物理口详情",
  "canvas.platformMatrixBtn": "查看各系统支持矩阵",

  // Device Popover
  "popover.vidPid": "VID:PID",
  "popover.physicalSlot": "物理口",
  "popover.companions": "USB2/3 同口联动",
  "popover.speed": "速率",
  "popover.serial": "序列号",
  "popover.mode": "识别模式",
  "popover.state": "当前状态",
  "popover.authorizedPeers": "已授权电脑",
  "popover.leasedBy": "当前占用",
  "popover.shareTo": "交给 {peer} 使用",
  "popover.shareSelectPeer": "选择目标电脑",
  "popover.noOnlinePeerHint": "当前无在线配对电脑，出于最小权限安全策略不会开启全局共享",
  "popover.startFirstHint": "请先点击左上角启动节点后再共享给远端电脑",
  "popover.unshare": "取消共享（收回本机）",
  "popover.attachSticky": "接入本机（防断连）",
  "popover.detach": "断开远程连接",
  "popover.close": "关闭",
  "popover.adbFastpathPill": "ADB 原生直通 · {addr}",
  "popover.adbCopyConnect": "复制 adb connect {addr}",
  "popover.storageFastpathPill": "U 盘文件级直挂 · {volume}",
  "popover.storageNfsPill": "NFSv3 极速直挂 · {volume}",
  "popover.storageWebdavFallbackPill": "U 盘 WebDAV 快通路",
  "popover.storageProtocolNfs": "NFSv3 内核极速直挂",
  "popover.storageProtocolWebdav": "WebDAV 文件直挂",
  "popover.storageMountPath": "本地挂载路径",
  "popover.storageWebdavUrl": "本地 WebDAV 地址",
  "popover.storageOpenFinder": "在访达中打开",
  "popover.storageOpenExplorer": "打开位置",
  "popover.storageCopyPath": "复制路径",
  "popover.storageCopyUrl": "复制地址",
  "popover.derpWarn": "当前通过 DERP 中继传输，刷机可能较慢",

  // Support Matrix & Local Runtime Modal
  "doctor.title": "跨系统支持矩阵",
  "doctor.subtitle": "一眼看清 Windows / Linux / macOS 共享与接收能力（macOS 快通路与微虚拟机已内置）",
  "doctor.recheck": "重新检测运行环境",
  "doctor.runtimeReadyMacos": "本机运行环境已就绪（macOS · 全内置开箱即用）",
  "doctor.runtimeReadyGeneric": "本机运行环境已就绪（{os} · 驱动完整）",
  "doctor.runtimeAttention": "本机运行环境缺少必需驱动（点击展开配置）",
  "doctor.runtimeSectionTitle": "本机运行环境与驱动状态",
  "doctor.runtimeExpand": "展开状态",
  "doctor.runtimeCollapse": "收起状态",
  "doctor.colDevice": "设备 / 场景",
  "doctor.colWinLinux": "Windows / Linux",
  "doctor.colWinLinuxSub": "共享 & 接收",
  "doctor.colMacHost": "macOS 共享端",
  "doctor.colMacHostSub": "给别人用",
  "doctor.colMacClient": "macOS 接收端",
  "doctor.colMacClientSub": "在本机用",
  "doctor.currentOsTag": "当前系统",
  "doctor.hostSectionTitle": "作为共享端",
  "doctor.hostSectionBadge": "Host A · 把本机设备给别人用",
  "doctor.hostReadyHero": "共享端已就绪",
  "doctor.hostMacosReadyCopy":
    "macOS 原生 IOKit 已就绪，插上手机、开发板或调试器即可直接共享给 Windows / Linux，无需虚拟机或任何额外驱动。",
  "doctor.hostGenericReadyCopy": "本机 USB 共享通道已就绪，可直接锁定物理口导出给远端电脑。",
  "doctor.hostNeedsAttention": "共享端需要配置",
  "doctor.hostNeedsAttentionCopy": "请按下方建议安装驱动或补充 USB 权限后，再将本机设备共享给远端电脑。",
  "doctor.clientSectionTitle": "作为接收端",
  "doctor.clientSectionBadge": "Client B · 在本机给别人设备刷机",
  "doctor.clientReadyHero": "接收端全协议已就绪",
  "doctor.clientBundledReadyHero": "内置刷机微虚拟机已就绪 · 开箱即用（免 Docker / 免 Homebrew）",
  "doctor.clientBundledReadyCopy": "已内置轻量级 Apple 原生虚拟化引擎与 ARM64 刷机内核，拖入远端手机或开发板即可直接执行 ADB / Fastboot / DFU / EDL 9008 刷机与调试。",
  "doctor.clientFastpathHero": "串口 / ADB 原生直通已就绪",
  "doctor.clientFastpathCopy":
    "远程串口调试与 ADB 连接可零虚拟机直接使用；仅在需要于本机执行 Fastboot / DFU / EDL 9008 等底层刷机时，才需按需安装轻量微虚拟机。",
  "doctor.clientNeedsAttention": "接收端缺少必需驱动",
  "doctor.clientNeedsAttentionCopy": "挂载远端 USB 设备需要安装虚拟 USB 控制器驱动，请按下方指引一键复制命令完成安装。",
  "doctor.statusOk": "已就绪",
  "doctor.statusOptional": "按需扩展",
  "doctor.statusWarn": "建议完善",
  "doctor.statusFail": "需要处理",
  "doctor.copyCmd": "复制命令",
  "doctor.copyRealCmd": "复制真实命令",
  "doctor.copied": "已复制",
  "doctor.fixActionInstallVfkit": "一键安装 vfkit",
  "doctor.fixActionBuildMicrovm": "一键构建镜像",
  "doctor.fixActionInstallUsbipd": "一键安装 usbipd-win",
  "doctor.fixActionLoadVhci": "一键加载 vhci_hcd",
  "doctor.fixConfirmTitle": "确认执行环境配置",
  "doctor.fixCommandLabel": "将执行以下命令",
  "doctor.fixTargetDirLabel": "镜像输出目录",
  "doctor.fixCancel": "取消",
  "doctor.fixConfirmRun": "确认执行",
  "doctor.fixRunning": "正在执行，请稍候...",
  "doctor.fixStop": "终止",
  "doctor.fixCompleted": "执行完成",
  "doctor.fixFailed": "执行未完成",
  "doctor.fixPrereqHomebrew": "未检测到 Homebrew，请先安装 Homebrew（https://brew.sh）后再一键安装 vfkit。",
  "doctor.fixPrereqContainer": "构建 Linux 微虚拟机镜像需要 Docker、Podman 或 OrbStack（建议先安装 OrbStack 或 Docker Desktop 后重试）。",
  "doctor.fixPrereqScript": "未在应用包内找到微虚拟机镜像构建脚本，请重新安装完整版 TailCable.app。",
  "doctor.fixPrereqWinget": "未检测到 winget，请先安装应用安装程序（App Installer）或手动安装 usbipd-win。",
  "doctor.fixPrereqPkexec": "未检测到 pkexec，请复制下方命令在终端使用 sudo 加载 vhci_hcd 模块。",
  "doctor.fixToastSuccess": "环境组件配置已完成，已自动刷新运行环境状态",
  "doctor.fixToastCancelled": "已终止正在执行的配置任务",
  "doctor.fixToastFailed": "配置执行失败：{reason}",
  "doctor.noChecks": "暂未获取到本机运行环境状态，请确认 tailcable CLI 已正确配置。",
  "doctor.legendHost": "共享端",
  "doctor.legendClient": "接收端",

  // Settings Drawer
  "settings.title": "设置",
  "settings.subtitle": "连接模式、外观与高级选项",
  "settings.restartBanner": "节点配置已修改，重启后生效",
  "settings.restartNow": "立即重启节点",
  "settings.transportMode": "连接模式",
  "settings.modeLan": "局域网直连",
  "settings.modeHybrid": "混合",
  "settings.modeTailscale": "Tailscale",
  "settings.modeLanHint": "免登录账号 · 同 Wi-Fi / 局域网毫秒级直连共享",
  "settings.modeHybridHint": "局域网即刻可用，同时支持 Tailscale 跨网远程刷机",
  "settings.modeTailscaleHint": "仅通过 Tailscale / Headscale 加密跨网连接",
  "settings.pairedLanTitle": "已配对的局域网设备",
  "settings.unpair": "取消配对",
  "settings.advancedToggle": "高级设置",
  "settings.appearanceAndLang": "外观与语言",
  "settings.themeAutoShort": "自动",
  "settings.themeLightShort": "浅色",
  "settings.themeDarkShort": "深色",
  "settings.langZhShort": "中文",
  "settings.langEnShort": "EN",
  "settings.groupNetwork": "节点与网络",
  "settings.hostname": "本机节点名",
  "settings.hostnamePlaceholder": "自动使用本机名称",
  "settings.controlServer": "控制服务器",
  "settings.tailscaleOfficial": "官方 Tailscale",
  "settings.headscaleCustom": "自建 Headscale",
  "settings.controlUrl": "Headscale 控制地址",
  "settings.controlUrlPlaceholder": "https://headscale.example.com",
  "settings.authKey": "预授权密钥 (AuthKey)",
  "settings.authKeyPlaceholder": "tskey-auth-...",
  "settings.authKeyHint": "仅暂存于当前会话内存中，绝不写入本地磁盘",
  "settings.ports": "网络端口",
  "settings.controlPort": "控制面端口",
  "settings.dataPort": "数据面端口",
  "settings.autoStart": "启动软件时自动开启节点",
  "settings.autoStartHint": "打开 TailCable 后自动连接局域网与异地节点，无需手动点击启动",
  "settings.ephemeral": "临时节点 (--ephemeral)",
  "settings.ephemeralHint": "退出离线后自动从 Tailnet 设备列表移除",
  "settings.noVhci": "仅作为共享端 (--no-vhci)",
  "settings.noVhciHint": "不挂载本机虚拟 USB 驱动，专注把本机 USB 共享出去",
  "settings.groupBackend": "后端与路径",
  "settings.cliPath": "自定义 tailcable 路径",
  "settings.cliPathPlaceholder": "留空自动定位内置或本机二进制",
  "settings.resolvedBinary": "当前生效路径",
  "settings.notResolved": "尚未解析",
  "settings.ipcEndpoint": "自定义 IPC 端点 (--ipc)",
  "settings.ipcPlaceholder": "留空使用默认本地 Socket / 回路地址",
  "settings.groupAppearance": "外观与语言",
  "settings.theme": "玻璃外观",
  "settings.themeDark": "深色玻璃",
  "settings.themeLight": "浅色玻璃",
  "settings.themeSystem": "跟随系统",
  "settings.language": "界面语言",
  "settings.resetDefaults": "恢复默认设置",

  "lan.pairButton": "局域网配对",
  "lan.connectPair": "连接配对",
  "lan.unpairedBadge": "局域网 · 未配对",
  "lan.waitingConfirm": "等待 {host} 确认...",
  "lan.waitingCode": "核对码",
  "lan.incomingTitle": "{host} ({ip}) 请求与本机局域网配对",
  "lan.incomingCodeLabel": "安全核对码",
  "lan.incomingReject": "拒绝",
  "lan.incomingApprove": "同意配对",
  "lan.modalTitle": "局域网配对",
  "lan.modalSubtitle": "同 Wi-Fi / 局域网免登录，1 键确认即可高速直连",
  "lan.tabNearby": "附近电脑",
  "lan.tabManual": "手动 IP / 配对码",
  "lan.noNearbyTitle": "正在搜索同一局域网内的电脑...",
  "lan.noNearbySub": "请确保另一台电脑已打开 TailCable 并处于同一 Wi-Fi / 局域网，或切换右侧标签使用手动 IP 配对",
  "lan.manualTargetLabel": "远端 IP 或 IP:端口",
  "lan.manualTargetPlaceholder": "192.168.1.42 或 192.168.1.42:32412",
  "lan.manualCodeLabel": "6 位配对码（无界面设备）",
  "lan.manualPairBtn": "使用配对码连接",
  "lan.manualRequestBtn": "发送 1 键配对请求",
  "lan.localCodeSection": "本机一次性配对码（供无界面 CLI / 服务器配对）",
  "lan.generateCode": "生成 6 位配对码",
  "lan.refreshCode": "刷新",
  "lan.codeExpires": "剩余 {secs} 秒有效",
  "lan.localIps": "本机局域网地址",
  "toast.lanPaired": "已与 {host} 完成局域网配对",
  "toast.lanUnpaired": "已取消与 {host} 的局域网配对",
  "toast.lanApproved": "已同意 {host} 的配对请求",
  "toast.lanRejected": "已拒绝 {host} 的配对请求",
  "lan.startLanNodeNow": "立即启动局域网节点",
  "toast.nodeStartFailed": "节点启动失败：{reason}",
  "toast.lanStartFirst": "请先启动本机节点以开启局域网发现与配对",

  // Toasts
  "toast.nodeStarted": "节点启动中，正在连接 Tailnet...",
  "toast.nodeStopped": "本机节点已停止",
  "toast.nodeRestarted": "正在按新配置重启节点...",
  "toast.shared": "已锁定物理口 {slot}，仅授权给 {peer} 使用",
  "toast.unshared": "已收回物理口 {slot}",
  "toast.attached": "已接入 {peer} 的设备（防断连自动重挂已开启）",
  "toast.detached": "已断开远程设备 {id}",
  "toast.needOnlineToShare": "请先点击左上角启动本机节点，再拖拽共享设备",
  "toast.needPeerToShare": "当前没有在线的配对电脑，出于最小权限原则已阻止全局共享",
  "toast.peerOffline": "{peer} 当前离线，无法共享设备给离线节点",
  "toast.copied": "已复制到剪贴板",
  "toast.copyFailed": "复制失败，请手动复制",
  "toast.invalidUrl": "已拦截不安全的外部链接，仅允许 http/https 地址",
  "toast.resetDone": "已恢复默认设置",
} as const;

export type I18nKey = keyof typeof ZH;

const EN: Record<I18nKey, string> = {
  "topbar.online": "Online",
  "topbar.needsLogin": "Login Required",
  "topbar.offline": "Offline",
  "topbar.starting": "Starting...",
  "topbar.startNode": "Start Node",
  "topbar.stopNode": "Stop Node",
  "topbar.openLogin": "Sign In",
  "topbar.soloHint": "Local View · Waiting for another computer to join",
  "topbar.refresh": "Refresh devices and network status",
  "topbar.doctor": "Support Matrix",
  "topbar.settings": "Settings",
  "topbar.winMinimize": "Minimize",
  "topbar.winMaximize": "Maximize",
  "topbar.winRestore": "Restore",
  "topbar.winClose": "Close",
  "topbar.peerCount": "{count} online",
  "topbar.peerOfflineTag": "Offline",

  "auth.bannerTitle": "Browser sign-in required to join your Tailscale / Headscale network",
  "auth.bannerAction": "Open Login Page",
  "auth.bannerCopy": "Copy URL",

  "canvas.localTag": "This Computer",
  "canvas.localOfflineSub": "Offline · Local USB only",
  "canvas.localOnlineSub": "{ip} · This Computer",
  "canvas.remoteOnlineSub": "{ip} · Online",
  "canvas.remoteOfflineSub": "Offline · Unreachable",
  "canvas.remoteOfflineTitle": "This computer is offline or on a different LAN",
  "canvas.remoteOfflineSubHint": "Ensure TailCable is running on the same Wi-Fi/LAN, or remove this stale pairing",
  "canvas.removePairedDevice": "Remove Paired Computer",
  "canvas.peerPortalTitle": "Waiting for Paired Computer",
  "canvas.peerPortalSub": "Start TailCable on another computer with the same account and it will appear here automatically",
  "canvas.peerPortalStartHint": "Start your local node in the top-left corner to discover peers",
  "canvas.noLocalUsbTitle": "No USB Devices Detected",
  "canvas.noLocalUsbSub": "Plug in a phone, dev board, or debugger and it will appear on the hardware tree below",
  "canvas.noRemoteUsbTitle": "No Shared Devices Yet",
  "canvas.noRemoteUsbSub": "Share a device from {peer}, or drag a local device here to lend it over WireGuard",
  "canvas.loadingRemote": "Inspecting remote shared devices...",
  "canvas.dragHintShare": "Drag to peer to share",
  "canvas.dragHintAttach": "Drag to this computer to attach",
  "canvas.dropToShare": "Drop to share with {peer}",
  "canvas.dropToUnshare": "Drop to reclaim locally",
  "canvas.dropToAttach": "Drop to attach · Sticky",
  "canvas.dropToDetach": "Drop to detach",
  "canvas.dropBlockedOffline": "Start node and pair an online computer first",
  "canvas.badgeFromLocal": "From Local · Port-Sticky",
  "canvas.badgeAttachedLocal": "Remote Attached · Sticky",
  "canvas.badgeAdbFastpath": "Native ADB · {addr}",
  "canvas.badgeStorageFastpath": "Drive Mounted · {volume}",
  "canvas.badgeStorageReady": "Storage Fast-Path · Ready",
  "canvas.badgeStorageNfsFastpath": "{volume} · NFSv3 Direct",
  "canvas.badgeStorageNfsReady": "NFSv3 Direct · Ready",
  "canvas.badgeRemoteStorageHint": "File-Level Mount",
  "canvas.badgeReenumerating": "Re-enumerating...",
  "canvas.badgeSharedAny": "Shared · Waiting",
  "canvas.tunnelLanDirect": "LAN Direct",
  "canvas.tunnelDirect": "Direct P2P",
  "canvas.tunnelDerp": "DERP Relay · {region} · Slower flashing",
  "canvas.tunnelPending": "Encrypted Tunnel Ready",
  "canvas.tunnelOffline": "Disconnected",
  "canvas.derpTooltip": "Traffic is relayed through DERP. Large firmware flashes may be slower or time out; check NAT/firewall for Direct P2P.",
  "canvas.dragTipFooter": "Drag device icons across computers to share or attach · Click for port details",
  "canvas.platformMatrixBtn": "View Platform Support Matrix",

  "popover.vidPid": "VID:PID",
  "popover.physicalSlot": "Physical Port",
  "popover.companions": "USB2/3 Companions",
  "popover.speed": "Speed",
  "popover.serial": "Serial",
  "popover.mode": "Mode",
  "popover.state": "State",
  "popover.authorizedPeers": "Authorized Peers",
  "popover.leasedBy": "Active Lease",
  "popover.shareTo": "Share with {peer}",
  "popover.shareSelectPeer": "Target Peer",
  "popover.noOnlinePeerHint": "No online peer available. Wildcard sharing is disabled for least-privilege security.",
  "popover.startFirstHint": "Start your local node first before sharing to a remote peer",
  "popover.unshare": "Stop Sharing (Reclaim)",
  "popover.attachSticky": "Attach Locally (Sticky)",
  "popover.detach": "Detach Remote Device",
  "popover.close": "Close",
  "popover.adbFastpathPill": "Native ADB Fast-Path · {addr}",
  "popover.adbCopyConnect": "Copy adb connect {addr}",
  "popover.storageFastpathPill": "File-Level Drive · {volume}",
  "popover.storageNfsPill": "NFSv3 Direct · {volume}",
  "popover.storageWebdavFallbackPill": "WebDAV Storage Fast-Path",
  "popover.storageProtocolNfs": "Kernel NFSv3 Fast-Path",
  "popover.storageProtocolWebdav": "WebDAV File Mount",
  "popover.storageMountPath": "Mount Path",
  "popover.storageWebdavUrl": "Local WebDAV URL",
  "popover.storageOpenFinder": "Open in Finder",
  "popover.storageOpenExplorer": "Open Location",
  "popover.storageCopyPath": "Copy Path",
  "popover.storageCopyUrl": "Copy URL",
  "popover.derpWarn": "Relayed via DERP — flashing may be slower",

  "doctor.title": "Cross-Platform Support Matrix",
  "doctor.subtitle": "Host Share & Client Receive capabilities across Windows, Linux & macOS (macOS fast-paths & Micro-VM built in)",
  "doctor.recheck": "Re-check Runtime",
  "doctor.runtimeReadyMacos": "Local runtime ready (macOS · All built-in, zero setup)",
  "doctor.runtimeReadyGeneric": "Local runtime ready ({os} · Drivers OK)",
  "doctor.runtimeAttention": "Required driver missing on this computer (expand to configure)",
  "doctor.runtimeSectionTitle": "Local Runtime & Driver Status",
  "doctor.runtimeExpand": "Show Details",
  "doctor.runtimeCollapse": "Hide Details",
  "doctor.colDevice": "Device / Scenario",
  "doctor.colWinLinux": "Windows / Linux",
  "doctor.colWinLinuxSub": "Host & Client",
  "doctor.colMacHost": "macOS Host",
  "doctor.colMacHostSub": "Host Share",
  "doctor.colMacClient": "macOS Client",
  "doctor.colMacClientSub": "Client Receive",
  "doctor.currentOsTag": "Current",
  "doctor.hostSectionTitle": "Host Share",
  "doctor.hostSectionBadge": "Host A · Share this computer's USB out",
  "doctor.hostReadyHero": "Host Share Ready",
  "doctor.hostMacosReadyCopy":
    "macOS native IOKit USB access is ready. Plug in phones, dev boards, or debuggers to share directly to Windows/Linux — zero VM or extra drivers needed.",
  "doctor.hostGenericReadyCopy": "Local USB sharing is ready with physical port-sticky export.",
  "doctor.hostNeedsAttention": "Host Share Needs Setup",
  "doctor.hostNeedsAttentionCopy": "Follow the steps below to enable local USB capture before sharing.",
  "doctor.clientSectionTitle": "Client Receive",
  "doctor.clientSectionBadge": "Client B · Attach & flash remote USB here",
  "doctor.clientReadyHero": "Full-Protocol Receive Ready",
  "doctor.clientBundledReadyHero": "Built-in Flashing Micro-VM Ready · Zero Setup (No Docker / No Homebrew)",
  "doctor.clientBundledReadyCopy": "Includes prebuilt Apple Virtualization runner and ARM64 Linux kernel with vhci_hcd — drag any remote device to flash ADB / Fastboot / DFU / EDL 9008 immediately.",
  "doctor.clientFastpathHero": "Native UART / ADB Fast-Path Ready",
  "doctor.clientFastpathCopy":
    "Remote UART serial & ADB work natively with zero VM. Only install the lightweight Micro-VM if you need full-protocol Fastboot / DFU / EDL 9008 flashing from macOS.",
  "doctor.clientNeedsAttention": "Client Receive Driver Missing",
  "doctor.clientNeedsAttentionCopy": "Mounting remote USB devices requires a virtual USB host controller driver.",
  "doctor.statusOk": "Ready",
  "doctor.statusOptional": "Optional",
  "doctor.statusWarn": "Recommended",
  "doctor.statusFail": "Action Needed",
  "doctor.copyCmd": "Copy Command",
  "doctor.copyRealCmd": "Copy Command",
  "doctor.copied": "Copied",
  "doctor.fixActionInstallVfkit": "Install vfkit",
  "doctor.fixActionBuildMicrovm": "Build Micro-VM Image",
  "doctor.fixActionInstallUsbipd": "Install usbipd-win",
  "doctor.fixActionLoadVhci": "Load vhci_hcd",
  "doctor.fixConfirmTitle": "Confirm Assisted Setup",
  "doctor.fixCommandLabel": "Command to execute",
  "doctor.fixTargetDirLabel": "Output directory",
  "doctor.fixCancel": "Cancel",
  "doctor.fixConfirmRun": "Confirm & Run",
  "doctor.fixRunning": "Running...",
  "doctor.fixStop": "Stop",
  "doctor.fixCompleted": "Completed",
  "doctor.fixFailed": "Did not complete",
  "doctor.fixPrereqHomebrew": "Homebrew was not found. Install Homebrew (https://brew.sh) first to install vfkit automatically.",
  "doctor.fixPrereqContainer": "Building the Linux Micro-VM image requires Docker, Podman, or OrbStack (install OrbStack or Docker Desktop first).",
  "doctor.fixPrereqScript": "Bundled Micro-VM build script was not found inside TailCable.app.",
  "doctor.fixPrereqWinget": "winget was not found. Install App Installer or install usbipd-win manually.",
  "doctor.fixPrereqPkexec": "pkexec was not found. Copy the command below and run it in a terminal with sudo.",
  "doctor.fixToastSuccess": "Setup completed — refreshed local runtime status",
  "doctor.fixToastCancelled": "Cancelled setup task",
  "doctor.fixToastFailed": "Setup failed: {reason}",
  "doctor.noChecks": "No local runtime checks returned. Check your tailcable CLI path in Settings.",
  "doctor.legendHost": "Host Share",
  "doctor.legendClient": "Client Receive",

  "settings.title": "Settings",
  "settings.subtitle": "Connection mode, appearance & advanced options",
  "settings.restartBanner": "Node settings changed — restart node to apply",
  "settings.restartNow": "Restart Node",
  "settings.transportMode": "Connection Mode",
  "settings.modeLan": "LAN Direct",
  "settings.modeHybrid": "Hybrid",
  "settings.modeTailscale": "Tailscale",
  "settings.modeLanHint": "Zero login · Sub-millisecond sharing on the same Wi-Fi / LAN",
  "settings.modeHybridHint": "Instant LAN pairing plus Tailscale remote access anywhere",
  "settings.modeTailscaleHint": "Tailscale / Headscale encrypted remote mesh only",
  "settings.pairedLanTitle": "Paired LAN Computers",
  "settings.unpair": "Unpair",
  "settings.advancedToggle": "Advanced Settings",
  "settings.appearanceAndLang": "Appearance & Language",
  "settings.themeAutoShort": "Auto",
  "settings.themeLightShort": "Light",
  "settings.themeDarkShort": "Dark",
  "settings.langZhShort": "中文",
  "settings.langEnShort": "EN",
  "settings.groupNetwork": "Node & Network",
  "settings.hostname": "Node Hostname",
  "settings.hostnamePlaceholder": "Auto-detect local computer name",
  "settings.controlServer": "Control Server",
  "settings.tailscaleOfficial": "Tailscale",
  "settings.headscaleCustom": "Headscale",
  "settings.controlUrl": "Headscale Control URL",
  "settings.controlUrlPlaceholder": "https://headscale.example.com",
  "settings.authKey": "Pre-Auth Key (AuthKey)",
  "settings.authKeyPlaceholder": "tskey-auth-...",
  "settings.authKeyHint": "Kept in memory for this session only — never persisted to disk",
  "settings.ports": "Network Ports",
  "settings.controlPort": "Control Port",
  "settings.dataPort": "Data Port",
  "settings.autoStart": "Auto-start node on launch",
  "settings.autoStartHint": "Automatically start your local TailCable node when opening the app",
  "settings.ephemeral": "Ephemeral Node (--ephemeral)",
  "settings.ephemeralHint": "Automatically removed from your Tailnet when offline",
  "settings.noVhci": "Host-Share Only (--no-vhci)",
  "settings.noVhciHint": "Skip local virtual USB driver attachment when only sharing out",
  "settings.groupBackend": "Backend & Paths",
  "settings.cliPath": "Custom tailcable CLI Path",
  "settings.cliPathPlaceholder": "Leave blank to auto-resolve bundled/local binary",
  "settings.resolvedBinary": "Resolved Binary",
  "settings.notResolved": "Not resolved yet",
  "settings.ipcEndpoint": "Custom IPC Endpoint (--ipc)",
  "settings.ipcPlaceholder": "Leave blank for default local socket / loopback",
  "settings.groupAppearance": "Appearance & Language",
  "settings.theme": "Glass Theme",
  "settings.themeDark": "Dark Glass",
  "settings.themeLight": "Light Glass",
  "settings.themeSystem": "System",
  "settings.language": "Language",
  "settings.resetDefaults": "Restore Defaults",

  "lan.pairButton": "LAN Pair",
  "lan.connectPair": "Pair",
  "lan.unpairedBadge": "LAN · Unpaired",
  "lan.waitingConfirm": "Waiting for {host} to approve...",
  "lan.waitingCode": "Verify Code",
  "lan.incomingTitle": "{host} ({ip}) wants to pair over LAN",
  "lan.incomingCodeLabel": "Verification Code",
  "lan.incomingReject": "Decline",
  "lan.incomingApprove": "Approve",
  "lan.modalTitle": "LAN Pairing",
  "lan.modalSubtitle": "Same Wi-Fi / LAN with zero login — 1-click approve for full-speed USB",
  "lan.tabNearby": "Nearby Computers",
  "lan.tabManual": "Manual IP / PIN",
  "lan.noNearbyTitle": "Searching for computers on your LAN...",
  "lan.noNearbySub": "Open TailCable on another computer on the same network, or switch tabs to pair by IP / PIN",
  "lan.manualTargetLabel": "Remote IP or IP:Port",
  "lan.manualTargetPlaceholder": "192.168.1.42 or 192.168.1.42:32412",
  "lan.manualCodeLabel": "6-Digit PIN (Headless / CLI)",
  "lan.manualPairBtn": "Pair with 6-Digit PIN",
  "lan.manualRequestBtn": "Send 1-Click Pair Request",
  "lan.localCodeSection": "This Computer's One-Time PIN (for headless CLI / servers)",
  "lan.generateCode": "Generate 6-Digit PIN",
  "lan.refreshCode": "Refresh",
  "lan.codeExpires": "Expires in {secs}s",
  "lan.localIps": "Local LAN IPs",
  "toast.lanPaired": "Paired with {host} over LAN",
  "toast.lanUnpaired": "Unpaired {host}",
  "toast.lanApproved": "Approved LAN pairing from {host}",
  "toast.lanRejected": "Declined LAN pairing from {host}",
  "lan.startLanNodeNow": "Start LAN Node Now",
  "toast.nodeStartFailed": "Node failed to start: {reason}",
  "toast.lanStartFirst": "Start your local node first to discover & pair on LAN",

  "toast.nodeStarted": "Starting node and connecting to Tailnet...",
  "toast.nodeStopped": "Local node stopped",
  "toast.nodeRestarted": "Restarting node with updated settings...",
  "toast.shared": "Port {slot} locked and shared exclusively with {peer}",
  "toast.unshared": "Reclaimed local port {slot}",
  "toast.attached": "Attached remote device from {peer} (sticky re-attach enabled)",
  "toast.detached": "Detached remote device {id}",
  "toast.needOnlineToShare": "Start your local node first before sharing USB devices",
  "toast.needPeerToShare": "No online paired computer found — blocked wildcard share for least-privilege safety",
  "toast.peerOffline": "{peer} is offline and cannot receive shared USB devices",
  "toast.copied": "Copied to clipboard",
  "toast.copyFailed": "Failed to copy to clipboard",
  "toast.invalidUrl": "Blocked unsafe URL — only http:// and https:// links are allowed",
  "toast.resetDone": "Restored default settings",
};

export function translate(
  locale: Locale,
  key: I18nKey,
  vars?: Record<string, string | number>,
): string {
  const dict = locale === "zh-CN" ? ZH : EN;
  let template: string = dict[key] ?? ZH[key] ?? key;
  if (vars) {
    for (const [k, v] of Object.entries(vars)) {
      template = template.replaceAll(`{${k}}`, String(v));
    }
  }
  return template;
}

export interface LocalizedDoctorCopy {
  title: string;
  summary: string;
  remediationNote?: string;
}

/**
 * Provides 100% natural, domain-accurate Chinese & English copy for every
 * `tailcable doctor` check so raw backend English never leaks into Chinese UI.
 */
export function localizeDoctorCheck(
  report: DoctorReport,
  locale: Locale,
): LocalizedDoctorCopy {
  const zh = locale === "zh-CN";
  const name = report.name;

  // Extract visible device count if present in IOKit summary (e.g. "1 device(s) visible")
  const devCountMatch = report.summary.match(/(\d+)\s+device/i);
  const devCountSuffixZh = devCountMatch
    ? `（当前已发现 ${devCountMatch[1]} 台本机 USB 设备）`
    : "";
  const devCountSuffixEn = devCountMatch
    ? ` (${devCountMatch[1]} local USB device(s) visible)`
    : "";

  switch (name) {
    case "macos.host.iokit_usb":
    case "macos.iokit_usb":
      return zh
        ? {
            title: "macOS IOKit 原生 USB 通道",
            summary:
              report.status === "ok"
                ? `已就绪${devCountSuffixZh}：可直接将插在本机的手机、开发板与调试器共享给 Windows / Linux，无需虚拟机或任何额外驱动。`
                : "无法通过 IOKit 读取 USB 总线拓扑，请检查 macOS 系统安全与隐私授权。",
            remediationNote:
              report.status === "ok"
                ? undefined
                : "请在「系统设置 → 隐私与安全性」中允许 TailCable 访问 USB 配件后重试。",
          }
        : {
            title: "macOS Native IOKit USB Access",
            summary:
              report.status === "ok"
                ? `Ready${devCountSuffixEn}: share local phones, dev boards, and debuggers directly to Windows/Linux with zero VM or extra drivers.`
                : report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    case "macos.client.fastpath":
      return zh
        ? {
            title: "串口 / ADB / U 盘原生快通路（零虚拟机）",
            summary:
              "已就绪：可在本机免虚拟机直接使用远端 UART 串口 PTY、ADB 调试（自动注册 adb devices）与 U 盘免驱动内核 NFSv3 极速直挂（千兆随机读写，访达直达）。",
          }
        : {
            title: "Native UART, ADB & NFSv3 Storage Fast-Path (Zero-VM)",
            summary:
              "Ready: attach remote UART serial PTYs, native ADB (auto-registered in adb devices), and driver-free kernel NFSv3 USB drive mounts (gigabit random R/W straight in Finder) with zero VM.",
          };

    case "macos.client.microvm_runtime":
    case "macos.microvm_runtime":
      return zh
        ? {
            title:
              report.status === "ok"
                ? "内置刷机微虚拟机运行时（vfkit）"
                : "全协议刷机微虚拟机运行时（vfkit / Lima / OrbStack）",
            summary:
              report.status === "ok"
                ? "已就绪 · 开箱即用（免 Docker / 免 Homebrew），支持在本机直接执行 Fastboot / DFU / EDL 9008 底层刷机。"
                : "尚未安装轻量级微虚拟机（仅在需要从 macOS 直接执行 Fastboot / DFU / EDL 9008 底层刷机时才需安装；仅共享本机设备或使用串口/ADB 时完全不需要）。",
            remediationNote:
              report.status === "ok"
                ? undefined
                : "推荐安装轻量级原生虚拟化组件 vfkit（也可选择 Lima 或 OrbStack）：",
          }
        : {
            title:
              report.status === "ok"
                ? "Built-in Flashing Micro-VM Runtime (vfkit)"
                : "Full-Protocol Flashing Micro-VM Runtime (vfkit / Lima / OrbStack)",
            summary:
              report.status === "ok"
                ? "Ready out of the box (no Docker / no Homebrew required) — full-protocol Fastboot / DFU / EDL 9008 flashing from macOS is enabled."
                : "Optional: only needed when flashing remote Fastboot / DFU / EDL 9008 devices directly from macOS (not needed for Host sharing or UART/ADB).",
            remediationNote:
              report.status === "ok"
                ? undefined
                : "Install lightweight Apple Virtualization runner vfkit via Homebrew:",
          };

    case "macos.client.microvm_image":
    case "macos.microvm_image":
      return zh
        ? {
            title:
              report.status === "ok"
                ? "内置微虚拟机 Linux 内核与刷机镜像"
                : "微虚拟机 Linux 内核与 Initramfs 镜像",
            summary:
              report.status === "ok"
                ? "内置 ARM64 Linux 内核（含 vhci_hcd）与工具镜像已就绪，拖入远端设备即可自动拉起通道。"
                : "尚未构建微虚拟机 Linux 内核镜像（仅在启用全协议刷机微虚拟机时需要）。",
            remediationNote:
              report.status === "ok"
                ? undefined
                : "点击「一键构建镜像」确认后即可自动生成包含 vhci_hcd 的轻量内核：",
          }
        : {
            title:
              report.status === "ok"
                ? "Built-in Micro-VM Linux Kernel & Flashing Image"
                : "Micro-VM Linux Kernel & Initramfs Image",
            summary:
              report.status === "ok"
                ? "Bundled ARM64 Linux kernel (with vhci_hcd) & Alpine flashing initramfs is ready out of the box."
                : "Optional: kernel/initramfs image is not built yet (only required for macOS Micro-VM full-protocol flashing).",
            remediationNote:
              report.status === "ok"
                ? undefined
                : "Click Build Micro-VM Image to compile the minimal vhci_hcd kernel and initramfs:",
          };

    case "windows.host.winusb":
    case "windows.winusb":
      return zh
        ? {
            title: "Windows WinUSB 原生设备共享",
            summary:
              report.status === "ok"
                ? "已就绪：支持通过 WinUSB 接口直接共享本机开发板与调试设备。"
                : "WinUSB 访问受限，请检查设备驱动绑定或管理员权限。",
            remediationNote: report.status === "ok" ? undefined : "可使用 Zadig 为目标接口绑定 WinUSB 驱动。",
          }
        : {
            title: "Windows WinUSB Native Sharing",
            summary: report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    case "windows.host.usbipd_win":
    case "windows.usbipd_win":
      return zh
        ? {
            title: "Windows 共享端捕获驱动（usbipd-win）",
            summary:
              report.status === "ok"
                ? "已安装 usbipd-win，可捕获并共享非 WinUSB 手机与专有驱动设备。"
                : "尚未安装 usbipd-win；如需将本机非 WinUSB 手机/刷机口共享给其他电脑，建议安装。",
            remediationNote: report.status === "ok" ? undefined : "使用 winget 一键安装 usbipd-win：",
          }
        : {
            title: "Windows Host USB Capture Driver (usbipd-win)",
            summary: report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    case "windows.client.usbip_win2":
    case "windows.usbip_win2":
      return zh
        ? {
            title: "Windows 接收端虚拟 USB 驱动（usbip-win2）",
            summary:
              report.status === "ok"
                ? "已安装 usbip-win2 UDE 虚拟主控驱动，可直接接收远端设备并在本机刷机。"
                : "未检测到 usbip-win2 虚拟 USB 驱动，接收远端手机/开发板前需先安装此驱动。",
            remediationNote: report.status === "ok" ? undefined : "请以管理员权限安装 usbip-win2 UDE 驱动：",
          }
        : {
            title: "Windows Client Virtual USB Driver (usbip-win2)",
            summary: report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    case "linux.host.usbfs_perms":
    case "linux.udev_permissions":
    case "linux.sysfs_usb":
      return zh
        ? {
            title: "Linux USB 拓扑与设备权限（udev / usbfs）",
            summary:
              report.status === "ok"
                ? "已就绪：当前用户拥有读取与共享 /dev/bus/usb 设备的权限。"
                : "当前用户缺少 /dev/bus/usb 读写权限，共享本机设备前需配置 udev 规则或加入 plugdev 组。",
            remediationNote: report.status === "ok" ? undefined : "配置 udev 规则并重新加载：",
          }
        : {
            title: "Linux USB Topology & Device Permissions (udev)",
            summary: report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    case "linux.client.vhci_hcd":
    case "linux.vhci_hcd":
      return zh
        ? {
            title: "Linux 内核虚拟 USB 驱动（vhci_hcd）",
            summary:
              report.status === "ok"
                ? "内核模块 vhci_hcd 已加载，可直接将远端设备挂载为本机原生 USB 设备。"
                : "尚未加载内核模块 vhci_hcd，挂载远端设备前请先加载模块。",
            remediationNote: report.status === "ok" ? undefined : "执行以下命令加载 vhci_hcd 内核模块：",
          }
        : {
            title: "Linux Kernel Virtual USB Driver (vhci_hcd)",
            summary: report.summary,
            remediationNote: report.remediation ?? undefined,
          };

    default:
      return {
        title: name.replace(/[._-]+/g, " "),
        summary: zh ? (report.status === "ok" ? "检测通过，已就绪。" : "检测到环境配置提示，请参考下方建议。") : report.summary,
        remediationNote: zh && report.remediation ? "建议执行以下修复命令：" : (report.remediation ?? undefined),
      };
  }
}

/**
 * Translates common backend attach / Micro-VM / ACL / OS errors into friendly,
 * actionable Chinese or English messages so users never face cryptic raw errors.
 */
export function localizeDaemonError(raw: string, locale: Locale = "zh-CN"): string {
  const cleaned = raw.replace(/^error:\s*/i, "").trim();
  if (!cleaned) {
    return locale === "zh-CN" ? "操作未能完成，请重试" : "Operation failed, please retry";
  }

  const lower = cleaned.toLowerCase();
  const zh = locale === "zh-CN";

  if (
    /micro-vm[\s\S]*is stopped/i.test(cleaned) ||
    /vm[\s\S]*is stopped/i.test(cleaned) ||
    lower.includes("micro-vm is not running")
  ) {
    return zh
      ? "当前 Mac 尚未启动 Linux 刷机微虚拟机（请在「支持矩阵 → 本机运行环境」查看状态，或将本机设备拖给 Windows / Linux 电脑使用）"
      : "Linux flashing Micro-VM is stopped on this Mac (check Support Matrix → Local Runtime, or drag local devices to a Windows/Linux peer).";
  }

  if (
    lower.includes("no micro-vm runtime installed") ||
    lower.includes("no linux micro-vm runtime") ||
    lower.includes("no supported micro-vm runtime")
  ) {
    return zh
      ? "当前 Mac 未安装微虚拟机运行时（仅在 Mac 上接收远端底层 USB 刷机时需安装 vfkit；本机共享设备出去无需安装）"
      : "No Micro-VM runtime installed on this Mac (only required for receiving remote Fastboot/DFU/EDL flashing on macOS; not needed for sharing local devices out).";
  }

  if (
    lower.includes("adb kill-server") ||
    (lower.includes("adb") &&
      (lower.includes("busy") ||
        lower.includes("claim") ||
        lower.includes("exclusiveaccess") ||
        lower.includes("exclusive access") ||
        lower.includes("kioreturnexclusiveaccess")))
  ) {
    return zh
      ? "共享端本机 `adb` 正在占用手机接口，请在共享端执行 `adb kill-server` 后重试"
      : "The host computer's local `adb` is holding this phone's USB interface — run `adb kill-server` on the host and retry.";
  }

  if (
    lower.includes("kioreturnexclusiveaccess") ||
    lower.includes("exclusiveaccess") ||
    lower.includes("exclusive access")
  ) {
    return zh
      ? "该设备接口正被共享端 macOS 内核独占（U 盘请保持在访达已挂载状态以使用自动文件级快通路；键鼠等 HID 设备受 macOS 内核限制暂不支持共享）"
      : "This USB interface is exclusively held by the host macOS kernel (keep USB drives mounted in Finder for the automatic file-level fast-path; HID keyboards/mice cannot be shared from macOS).";
  }

  if (lower.includes("vm:usbip") || lower.includes("connection refused")) {
    return zh
      ? "微虚拟机连接 USB/IP 桥接失败（请确认两台电脑均为最新版 TailCable 且共享端未占用该设备）"
      : "Micro-VM failed to connect to the USB/IP bridge (ensure both computers run the latest TailCable and the host is not holding the device exclusively).";
  }

  if (
    lower.includes("no such file or directory") ||
    lower.includes("os error 2") ||
    lower.includes("program not found")
  ) {
    return zh
      ? "找不到所需的系统辅助工具（请打开「支持矩阵 → 本机运行环境」检查对应端驱动或运行时状态）"
      : "Required system helper tool not found (open Support Matrix → Local Runtime to check driver/runtime status).";
  }

  if (lower.includes("already active") || lower.includes("already attached")) {
    return zh ? "该远端设备已处于挂载状态" : "This remote device is already attached.";
  }

  if (
    lower.includes("unauthorized") ||
    lower.includes("not authorized") ||
    lower.includes("not allowed") ||
    lower.includes("access denied")
  ) {
    return zh
      ? "对方电脑未授权本机访问该端口，请先确认权限或重新配对"
      : "The remote computer has not authorized this machine for that port — verify permissions or re-pair.";
  }

  if (
    lower.includes("slotbusy") ||
    lower.includes("slot busy") ||
    lower.includes("already leased") ||
    lower.includes("exclusively leased")
  ) {
    return zh
      ? "该设备正被其他电脑独占使用中"
      : "This USB slot is currently exclusively leased by another computer.";
  }

  return cleaned;
}

export interface MacOsHostNotice {
  tone: "info" | "warning";
  text: string;
}

/**
 * Returns a calm notice when inspecting a local macOS USB device:
 * - Mass Storage (`0x08` / `mass_storage` / `uf2_mass_storage`): positive `"info"`
 *   explaining TailCable's automatic macOS USB Storage File-Level Fast-Path.
 * - Pure HID (`0x03`): `"warning"` noting macOS kernel exclusive ownership.
 * Never blocks Share; returns `null` on Windows/Linux or for unaffected devices.
 */
export function getMacOsHostNotice(
  hostOs: HostOs,
  device: UsbDeviceSummary | null | undefined,
  locale: Locale = "zh-CN",
): MacOsHostNotice | null {
  if (hostOs !== "macos" || !device) {
    return null;
  }

  const interfaces = device.interfaces ?? [];
  const zh = locale === "zh-CN";

  const isMassStorage =
    device.inferred_mode === "mass_storage" ||
    device.inferred_mode === "uf2_mass_storage" ||
    device.device_class === 0x08 ||
    interfaces.some((iface) => iface.class === 0x08);

  if (isMassStorage) {
    return {
      tone: "info",
      text: zh
        ? "自动启用 macOS U 盘文件级挂载快通路：共享后对方电脑可直接读写挂载（无需从本机卸载，支持双向文件同步）；如需远端格式化、分区或烧录启动盘，请从 Windows / Linux 端共享。"
        : "macOS USB Storage File-Level Fast-Path enabled automatically: the remote computer mounts this drive read/write without unmounting from your Mac. For raw formatting, partitioning, or boot-disk imaging, share from Windows or Linux.",
    };
  }

  const isPureHid =
    interfaces.length > 0 && interfaces.every((iface) => iface.class === 0x03);

  if (isPureHid) {
    return {
      tone: "warning",
      text: zh
        ? "提示：macOS 系统内核独占键鼠 HID 接口，暂不支持作为共享端裸透传；建议优先共享手机（ADB / Fastboot）或开发板（串口 / JTAG / DFU）。"
        : "Note: macOS exclusively claims HID keyboard/mouse interfaces at the kernel level and cannot share them raw. Prefer sharing phones (ADB / Fastboot) or dev boards (Serial / JTAG / DFU).",
    };
  }

  return null;
}

export function getMacOsHostRestrictionHint(
  hostOs: HostOs,
  device: UsbDeviceSummary | null | undefined,
  locale: Locale = "zh-CN",
): string | null {
  return getMacOsHostNotice(hostOs, device, locale)?.text ?? null;
}
