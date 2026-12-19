ShemBuild __VERSION__ — рання alpha-збірка для Windows x64

Встановлення
1. Запустіть ShemBuild-Setup-__VERSION__-win-x64.exe. Інсталятор встановлюється для поточного користувача й не потребує прав адміністратора.
2. Або розпакуйте ZIP і запустіть ShemBuild.App.exe — це єдиний самодостатній файл, додаткові рантайми не потрібні.

Застосунок перевіряє GitHub Releases під час запуску та за кнопкою «Оновлення». Оновлення завантажується з GitHub, звіряється за SHA-256 і встановлюється з перезапуском застосунку. Інсталятор не підписаний сертифікатом, тому SmartScreen може попередити; порівняйте SHA-256 із даними релізу.

Відкрийте Java Edition файл .schem і підтвердьте або виберіть версію Minecraft. Ресурси Mojang завантажуються за потреби й зберігаються в локальному кеші. Для Bedrock Edition .mcstructure виберіть ZIP-ресурсний пакет Bedrock кнопкою архіву ресурсів (з blocks.json і textures/terrain_texture.json); автоматичне завантаження Bedrock-пакета не виконується. Bedrock-файл не містить версії Minecraft, тому мітка версії в діалозі — лише підпис для ресурсів. Перегляд не змінює вихідний файл.

Обмеження: блоки зі спеціальними моделями сутностей або рідин у Java (таблички, ліжка, банери, вода тощо) не мають геометрії в ресурсному пакеті; застосунок позначає їх як «не відображено», а їхні кількості лишаються в списку матеріалів. У 11 перевірених Java-зразках не було відсутніх моделей чи текстур. Bedrock-перегляд підтримує кілька шарів block_indices: додаткові шари (наприклад, вода в waterlogged-блоках) показуються як напівпрозорі накладення й додаються до матеріалів; невідомі блоки та властивості позначаються, а не вилучаються мовчки. Геометрія частини Bedrock-блоків спрощена до повного куба або базової форми. У перевірених 314 файлах .mcstructure не було відсутніх блоків, а 8 Git LFS pointer-файлів і 5 файлів із не-NBT вмістом відхилено з повідомленням. Сумісність із конкретними версіями Minecraft не заявляється. Після 750 000 відкритих граней застосунок показує попередження й продовжує рендеринг до аварійної межі 5 000 000 граней.

---

ShemBuild __VERSION__ — early alpha for Windows x64

Installation
1. Run ShemBuild-Setup-__VERSION__-win-x64.exe. The installer is per-user and does not require administrator rights.
2. Alternatively, extract the ZIP and run ShemBuild.App.exe — it is a single self-contained executable and needs no additional runtimes.

The app checks GitHub Releases at startup and from the Updates button. It downloads an update from GitHub, verifies its SHA-256, and installs it with an app restart. The installer is unsigned, so SmartScreen may warn; compare its SHA-256 with the release data.

Open a Java Edition .schem file and confirm or choose the Minecraft version. Mojang resources are downloaded when needed and kept in the local cache. For a Bedrock Edition .mcstructure, choose a Bedrock resource pack ZIP (with blocks.json and textures/terrain_texture.json) using the resource archive button; Bedrock packs are not downloaded automatically. A Bedrock file has no Minecraft version field, so the version label in the dialog is only a label for the resources. Viewing never modifies the source file.

Limitation: blocks with special entity or fluid models in Java (signs, beds, banners, water, and similar) have no geometry in the resource pack; the app reports them as not displayed while keeping their counts in the material list. The 11 checked Java samples had no missing models or textures. Bedrock viewing supports multiple block_indices layers: additional layers (for example, waterlogged water) render as translucent overlays and are included in material counts; unknown blocks and properties are reported rather than silently dropped. Geometry for some Bedrock blocks is simplified to a full cube or a basic form. The 314 checked .mcstructure files had no missing blocks, and 8 Git LFS pointers plus 5 non-NBT files were rejected with a message. Compatibility with specific Minecraft versions is not claimed. Above 750,000 exposed faces the app shows a warning and continues rendering up to the 5,000,000-face emergency ceiling.
