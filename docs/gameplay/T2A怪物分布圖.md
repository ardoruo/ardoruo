在《網路創世紀》（Ultima Online）中，**失落大陸（Lost Lands）******是隨《第二紀元》（The Second Age, T2A）資料片加入的廣大區域，位於 Felucca 與 Trammel 主地圖（********`Map 0`**** ****/**** ****`Map 1`********）的西南角。它最大的特色是******沒有傳統城牆包圍的超大主城**，而是以叢林、沙漠、峽谷、火山與地底洞窟構成的開放探索與打寶地圖，兼具經典冒險氛圍與高強度遭遇。

以下整理 **Delucia**、**Papua**、**Terathan Keep** 與周邊區域的特徵與常見怪物點：

---

### 1. Delucia（德魯西亞 / 叢林前哨站）

- **區域特徵**：
  
  - 位於失落大陸中北部叢林與峽谷交界處，是一座**沒有城牆、與自然地形融合的開放式城鎮**。
  
  - 具備銀行、商店、旅店與基本補給機能，但因為缺乏高牆防禦，在 Felucca 規則下更容易出現野外襲擊與 PvP 遭遇；在 Trammel 則為節奏較悠閒的打寶與補給中繼點。

- **周邊常見怪物與刷怪點**：
  
  - **森林與峽谷地帶**：Ettin（雙頭巨人）、Troll（食人魔）、Lizardman（蜥蜴人）、Harpy（鳥身女妖）、Gargoyle（石像鬼）與各類元素怪（Earth / Air Elemental）。
  
  - **較深處或山丘/洞窟邊緣**：Ogre Lord（食人魔領主）、Drake（幼龍）或高階野生生物。

---

### 2. Papua（帕普阿 / 南方叢林與海岸聚落）

- **區域特徵**：
  
  - 位於失落大陸南方熱帶叢林與海岸一帶，同樣採**開放式無城牆聚落**設計，周圍環繞濃密雨林、沼澤與沙灘。
  
  - 氛圍偏遠、探索感強，適合搭配周圍叢林刷怪與海邊/島嶼路線串聯。

- **周邊常見怪物與刷怪點**：
  
  - **叢林與沼澤區**：Lizardman、Troll、Giant Serpent（巨蛇）、Alligator / Crocodile（鱷魚）、Scorpion（巨蠍）與 Ratman（鼠人）。
  
  - **偏僻林地與高地**：Ogre / Ogre Lord、Ettin、Gargoyle 與元素系怪物。

---

### 3. Terathan Keep（特拉森要塞 / 蛛魔與蛇人據點）

- **區域特徵**：
  
  - 位於失落大陸西側山谷與要塞地帶，是 T2A 時期最具代表性的**蛛魔（Terathan）與蛇人（Ophidian）主題區域**，包含外部要塞聚落與深入地底的洞窟/巢穴結構。
  
  - 怪物群聚度高，且常有多隻單位協同攻擊，對走位、控場與清怪效率有一定要求。

- **常見怪物與刷怪點**：
  
  - **Terathan 蛛魔族**：Terathan Drone（工蜂/雄蛛）、Terathan Warrior（戰士）、Terathan Matriarch（母后，高階法系/召喚型單位）。
  
  - **Ophidian 蛇人族**：Ophidian Apprentice、Ophidian Shaman、Ophidian Warrior、Ophidian Enforcer、Ophidian Matriarch。
  
  - **要塞外圍與通道**：常混雜 Scorpion、Giant Spider、Gargoyle 或周邊野外怪物。

---

### 4. 失落大陸其他代表性區域與怪物點

除了上述三處核心地標外，T2A 失落大陸還有幾個關鍵區域常與打寶路線綁定：

- **Fire Dungeon（火洞）與周邊火島地帶**
  
  - **特徵**：高溫熔岩與洞窟環境，怪物以火系與惡魔系為主，打寶與金幣產出可觀，同時也是經典的高風險區域之一。
  
  - **常見怪物**：Hell Hound（地獄犬）、Lava Lizard（熔岩蜥蜴）、Daemon（惡魔）、Efreet（火精靈/魔神）、Fire Gargoyle。

- **大沙漠與綠洲/峽谷地帶（Desert & Canyons）**
  
  - **特徵**：幅員遼闊、視野開闊但地形複雜，適合長距離巡航、找尋特定怪物點或進行野外遭遇戰。
  
  - **常見怪物**：Scorpion、Giant Serpent、Sand Vortex、Earth / Air Elemental、Ogre Lord。

- **地下通道與隱蔽洞窟**
  
  - 失落大陸地表與地下之間有多處洞窟/通道相連（例如通往特定怪物巢穴或地下區域的入口），常刷出不死系、石像鬼、元素怪或高階守衛。

---

### 伺服器設定與玩法設計參考

若你在 **ArdorUO** 中規劃 T2A 失落大陸的 Region 與刷怪點（Spawner）：

1. **城鎮緩衝區 vs. 野外刷怪區**：Delucia 與 Papua 雖然沒有城牆，但城鎮核心區應設為安全/補給判定區，外圍數十格再銜接野外 Spawner，避免怪物直接刷進銀行或 NPC 旁邊。

2. **群組刷怪（Pack Spawn）**：Terathan Keep 的蛛魔與蛇人非常適合使用 `min_pack`～`max_pack` 的群組生成設定，更能還原 T2A 區域的壓迫感與節奏。

3. **Felucca 與 Trammel 差異化**：若雙大陸共用同一套 T2A 地圖座標，可透過 `MapId` 區分 PvP 規則與部分高階生成/祭壇機制。
