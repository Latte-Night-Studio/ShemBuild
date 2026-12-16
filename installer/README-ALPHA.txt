ShemBuild __VERSION__ — рання alpha-збірка для Windows x64

Встановлення
1. Запустіть ShemBuild-Setup-__VERSION__-win-x64.exe. Інсталятор встановлюється для поточного користувача й не потребує прав адміністратора.
2. Або розпакуйте ZIP і запустіть ShemBuild.App.exe — це єдиний самодостатній файл, додаткові рантайми не потрібні.

Застосунок перевіряє GitHub Releases під час запуску та за кнопкою «Оновлення». Оновлення завантажується з GitHub, звіряється за SHA-256 і встановлюється з перезапуском застосунку. Інсталятор не підписаний сертифікатом, тому SmartScreen може попередити; порівняйте SHA-256 із даними релізу.

Відкрийте Java Edition файл .schem і підтвердьте або виберіть версію Minecraft. Ресурси Mojang завантажуються за потреби й зберігаються в локальному кеші. Перегляд не змінює вихідний файл.

Обмеження: блоки зі спеціальними моделями сутностей або рідин (таблички, ліжка, банери, вода тощо) не мають геометрії в ресурсному пакеті; застосунок позначає їх як «не відображено», а їхні кількості лишаються в списку матеріалів. У перевірених 11 зразках не було відсутніх моделей чи текстур. Сумісність із конкретними версіями Minecraft не заявляється. Після 750 000 відкритих граней застосунок показує попередження й продовжує рендеринг до аварійної межі 5 000 000 граней; найбільший перевірений зразок має 2 269 856 граней.

---

ShemBuild __VERSION__ — early alpha for Windows x64

Installation
1. Run ShemBuild-Setup-__VERSION__-win-x64.exe. The installer is per-user and does not require administrator rights.
2. Alternatively, extract the ZIP and run ShemBuild.App.exe — it is a single self-contained executable and needs no additional runtimes.

The app checks GitHub Releases at startup and from the Updates button. It downloads an update from GitHub, verifies its SHA-256, and installs it with an app restart. The installer is unsigned, so SmartScreen may warn; compare its SHA-256 with the release data.

Open a Java Edition .schem file and confirm or choose the Minecraft version. Mojang resources are downloaded when needed and kept in the local cache. Viewing a schematic never modifies the source file.

Limitation: blocks with special entity or fluid models (signs, beds, banners, water, and similar) have no geometry in the resource pack; the app reports them as not displayed while keeping their counts in the material list. The 11 checked samples had no missing models or textures. Compatibility with specific Minecraft versions is not claimed. Above 750,000 exposed faces the app shows a warning and continues rendering up to the 5,000,000-face emergency ceiling; the largest checked sample has 2,269,856 faces.
