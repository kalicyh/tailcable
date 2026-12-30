import { Image, token, type ImageAsset } from "nsh";
import activityIcon from "../../assets/icons/activity.svg";
import alertTriangleIcon from "../../assets/icons/alert-triangle.svg";
import arrowLeftIcon from "../../assets/icons/arrow-left.svg";
import arrowLeftRightIcon from "../../assets/icons/arrow-left-right.svg";
import arrowRightIcon from "../../assets/icons/arrow-right.svg";
import checkCircleIcon from "../../assets/icons/check-circle.svg";
import copyIcon from "../../assets/icons/copy.svg";
import cpuIcon from "../../assets/icons/cpu.svg";
import externalLinkIcon from "../../assets/icons/external-link.svg";
import globeIcon from "../../assets/icons/globe.svg";
import gripVerticalIcon from "../../assets/icons/grip-vertical.svg";
import languagesIcon from "../../assets/icons/languages.svg";
import laptopIcon from "../../assets/icons/laptop.svg";
import linkIcon from "../../assets/icons/link.svg";
import lockIcon from "../../assets/icons/lock.svg";
import monitorIcon from "../../assets/icons/monitor.svg";
import moonIcon from "../../assets/icons/moon.svg";
import networkIcon from "../../assets/icons/network.svg";
import playIcon from "../../assets/icons/play.svg";
import refreshIcon from "../../assets/icons/refresh.svg";
import rotateCcwIcon from "../../assets/icons/rotate-ccw.svg";
import serverIcon from "../../assets/icons/server.svg";
import settingsIcon from "../../assets/icons/settings.svg";
import shieldCheckIcon from "../../assets/icons/shield-check.svg";
import smartphoneIcon from "../../assets/icons/smartphone.svg";
import squareIcon from "../../assets/icons/square.svg";
import sunIcon from "../../assets/icons/sun.svg";
import terminalIcon from "../../assets/icons/terminal.svg";
import unplugIcon from "../../assets/icons/unplug.svg";
import usbIcon from "../../assets/icons/usb.svg";
import wifiIcon from "../../assets/icons/wifi.svg";
import xCircleIcon from "../../assets/icons/x-circle.svg";
import zapIcon from "../../assets/icons/zap.svg";

const ICONS = {
  activity: activityIcon,
  "alert-triangle": alertTriangleIcon,
  "arrow-left": arrowLeftIcon,
  "arrow-left-right": arrowLeftRightIcon,
  "arrow-right": arrowRightIcon,
  "check-circle": checkCircleIcon,
  copy: copyIcon,
  cpu: cpuIcon,
  "external-link": externalLinkIcon,
  globe: globeIcon,
  "grip-vertical": gripVerticalIcon,
  languages: languagesIcon,
  laptop: laptopIcon,
  link: linkIcon,
  lock: lockIcon,
  monitor: monitorIcon,
  moon: moonIcon,
  network: networkIcon,
  play: playIcon,
  refresh: refreshIcon,
  "rotate-ccw": rotateCcwIcon,
  server: serverIcon,
  settings: settingsIcon,
  "shield-check": shieldCheckIcon,
  smartphone: smartphoneIcon,
  square: squareIcon,
  sun: sunIcon,
  terminal: terminalIcon,
  unplug: unplugIcon,
  usb: usbIcon,
  wifi: wifiIcon,
  "x-circle": xCircleIcon,
  zap: zapIcon,
} as const satisfies Record<string, ImageAsset>;

export type IconName = keyof typeof ICONS;

export type IconColorToken =
  | "foreground"
  | "muted-foreground"
  | "primary"
  | "primary-foreground"
  | "secondary-foreground"
  | "destructive"
  | "destructive-foreground"
  | "success"
  | "success-text"
  | "warning"
  | "warning-text"
  | "danger-text"
  | "info"
  | "info-text";

export function Icon(props: {
  name: IconName;
  size?: number;
  color?: IconColorToken;
}) {
  const size = () => props.size ?? 16;
  const colorName = () => props.color ?? "foreground";

  return (
    <Image
      src={ICONS[props.name]}
      style={{
        width: size(),
        height: size(),
        tintColor: token(colorName()),
      }}
    />
  );
}
