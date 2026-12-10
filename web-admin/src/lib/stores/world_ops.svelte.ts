/** 世界運維頁面的跨頁導覽目標。 */
export type WorldOpsRequestedPage = 'world-ops' | null;

let focusSerial = $state<number | null>(null);
let focusToken = $state(0);
let requestedPage = $state<WorldOpsRequestedPage>(null);

/**
 * 世界運維跨頁狀態：角色詳情資產分頁可要求切換至世界運維頁，
 * 並自動帶入物品 Serial 進行全服追蹤。
 */
export const worldOpsStore = {
  /** 目前待追蹤的物品 Serial；`ItemTracePanel` 套用後會清除。 */
  get focusSerial(): number | null {
    return focusSerial;
  },
  /** 追蹤請求序號；每次要求追蹤遞增，供頁面辨識新請求。 */
  get focusToken(): number {
    return focusToken;
  },
  /** 待切換頁面；由 `App` 消費後歸零。 */
  get requestedPage(): WorldOpsRequestedPage {
    return requestedPage;
  },

  /** 要求切換至世界運維頁並追蹤指定物品 Serial。 */
  openItem(serial: number): void {
    focusSerial = serial;
    focusToken += 1;
    requestedPage = 'world-ops';
  },

  /** 清除待追蹤 Serial。 */
  clearFocus(): void {
    focusSerial = null;
  },

  /** 讀取並清除頁面切換請求。 */
  consumeRequestedPage(): WorldOpsRequestedPage {
    const page = requestedPage;
    requestedPage = null;
    return page;
  },
};
