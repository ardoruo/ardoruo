/** 跨頁定位房屋所需的最小資訊。 */
export interface HousingFocus {
  /** 房屋持久化 ID */
  house_id: number;
  /** 房屋名稱 */
  name: string;
  /** 屋主網絡序列號 */
  owner_serial: number;
  /** 屋主角色名稱 */
  owner_name: string;
  /** 地圖 ID */
  map_id: number;
  /** X 座標 */
  x: number;
  /** Y 座標 */
  y: number;
  /** Z 座標 */
  z: number;
}

/** 目前請求切換的頁面（僅在需要跨頁導覽時使用）。 */
export type HousingRequestedPage = 'housing' | null;

let focusHouse = $state<HousingFocus | null>(null);
let focusToken = $state(0);
let requestedPage = $state<HousingRequestedPage>(null);
let demolishedHouseIds = $state<readonly number[]>([]);

/**
 * 房屋管理跨頁狀態：角色詳情抽屜可要求切換至房屋頁並定位房屋，
 * 拆除完成後記錄已移除的房屋 ID，供角色詳情即時過濾。
 */
export const housingStore = {
  /** 目前待定位的房屋；`HousesPage` 套用後會清除。 */
  get focusHouse(): HousingFocus | null {
    return focusHouse;
  },
  /** 定位請求序號；每次要求定位遞增，供頁面辨識新請求。 */
  get focusToken(): number {
    return focusToken;
  },
  /** 待切換頁面；由 `App` 消費後歸零。 */
  get requestedPage(): HousingRequestedPage {
    return requestedPage;
  },
  /** 已在本機工作階段確認拆除的房屋 ID。 */
  get demolishedHouseIds(): readonly number[] {
    return demolishedHouseIds;
  },

  /** 要求切換至房屋管理頁並定位指定房屋。 */
  openHouse(focus: HousingFocus): void {
    focusHouse = focus;
    focusToken += 1;
    requestedPage = 'housing';
  },

  /** 清除待定位房屋（保留已拆除紀錄）。 */
  clearFocus(): void {
    focusHouse = null;
  },

  /** 讀取並清除頁面切換請求。 */
  consumeRequestedPage(): HousingRequestedPage {
    const page = requestedPage;
    requestedPage = null;
    return page;
  },

  /** 記錄房屋已拆除，角色詳情將即時隱藏該房屋。 */
  markDemolished(houseId: number): void {
    if (demolishedHouseIds.includes(houseId)) {
      return;
    }

    demolishedHouseIds = [...demolishedHouseIds, houseId];
  },

  /** 查詢房屋是否已在本機工作階段被拆除。 */
  isDemolished(houseId: number): boolean {
    return demolishedHouseIds.includes(houseId);
  },
};
