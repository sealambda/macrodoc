# SPDX-License-Identifier: MPL-2.0
"""Static CC0-1.0 Poly Haven HDRI and PBR counter texture catalog metadata.

Defines the repo-pinned core catalog (1K & 2K MD5 pins) and the Wave-B2
expansion asset IDs used by `fetch_cc0_assets.py`.
"""

from __future__ import annotations

from typing import Any

POLYHAVEN_HDRIS: list[dict] = [
    {
        "id": "photo_studio_01",
        "relpath": "hdris/photo_studio_01_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/photo_studio_01_1k.hdr",
        "md5": "4c8387fcee212ab164636994067085fe",
        "spdx": "CC0-1.0",
    },
    {
        "id": "white_home_studio",
        "relpath": "hdris/white_home_studio_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/white_home_studio_1k.hdr",
        "md5": "db56f6ecb642b58f862125219d267d20",
        "spdx": "CC0-1.0",
    },
    {
        "id": "reading_room",
        "relpath": "hdris/reading_room_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/reading_room_1k.hdr",
        "md5": "26f7c1c371810a2795349d0588486a65",
        "spdx": "CC0-1.0",
    },
    {
        "id": "unfinished_office",
        "relpath": "hdris/unfinished_office_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/unfinished_office_1k.hdr",
        "md5": "1627e93320c94747f0597f8ac8142ff4",
        "spdx": "CC0-1.0",
    },
    {
        "id": "studio_small_03",
        "relpath": "hdris/studio_small_03_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/studio_small_03_1k.hdr",
        "md5": "74e6ef69ea9024c2cc25b3a7de8ec2f7",
        "spdx": "CC0-1.0",
    },
    {
        "id": "brown_photostudio_02",
        "relpath": "hdris/brown_photostudio_02_1k.hdr",
        "url": "https://dl.polyhaven.org/file/ph-assets/HDRIs/hdr/1k/brown_photostudio_02_1k.hdr",
        "md5": "1362911793f932724326e6e56421f102",
        "spdx": "CC0-1.0",
    },
]

POLYHAVEN_TEXTURES: list[dict] = [
    # >= 40% white-on-white / light-surface hard negatives (5 of 10 surfaces = 50% pool)
    {
        "id": "marble_01",
        "category": "white_marble",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/marble_01/marble_01_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/marble_01/marble_01_diff_1k.jpg",
                "04325ced5018eb8a2e598a4ef69cb176",
            ),
            "rough": (
                "textures/marble_01/marble_01_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/marble_01/marble_01_rough_1k.jpg",
                "59cef1be1b7376c9d0dcc7a64adf7882",
            ),
            "nor_gl": (
                "textures/marble_01/marble_01_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/marble_01/marble_01_nor_gl_1k.jpg",
                "fa073d722cde733c1bd6cc6e8897c8e3",
            ),
        },
    },
    {
        "id": "white_plaster_02",
        "category": "white_formica_matte",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/white_plaster_02/white_plaster_02_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_plaster_02/white_plaster_02_diff_1k.jpg",
                "7b10c2686bcfd76d1f309a20fd06b57e",
            ),
            "rough": (
                "textures/white_plaster_02/white_plaster_02_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_plaster_02/white_plaster_02_rough_1k.jpg",
                "8b28f263360b8c4ddbdc4f7c650c4eeb",
            ),
            "nor_gl": (
                "textures/white_plaster_02/white_plaster_02_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_plaster_02/white_plaster_02_nor_gl_1k.jpg",
                "55fc03203ebf1dc703a380fde93ff502",
            ),
        },
    },
    {
        "id": "white_maple_veneer",
        "category": "light_birch_maple",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/white_maple_veneer/white_maple_veneer_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_maple_veneer/white_maple_veneer_diff_1k.jpg",
                "33f613aa2b8f215f390e897165948b9c",
            ),
            "rough": (
                "textures/white_maple_veneer/white_maple_veneer_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_maple_veneer/white_maple_veneer_rough_1k.jpg",
                "cae64b97e4d49ed4212f692eb2cf560e",
            ),
            "nor_gl": (
                "textures/white_maple_veneer/white_maple_veneer_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/white_maple_veneer/white_maple_veneer_nor_gl_1k.jpg",
                "b4f8e50d663c93a7e51b4bd4cfce945c",
            ),
        },
    },
    {
        "id": "rough_linen",
        "category": "white_linen",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/rough_linen/rough_linen_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/rough_linen/rough_linen_diff_1k.jpg",
                "663db789fb075462b685c1f740e58930",
            ),
            "rough": (
                "textures/rough_linen/rough_linen_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/rough_linen/rough_linen_rough_1k.jpg",
                "a380b24cc43cff88c39510305ebf0020",
            ),
            "nor_gl": (
                "textures/rough_linen/rough_linen_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/rough_linen/rough_linen_nor_gl_1k.jpg",
                "3350269a2e9c472aa406bd3cc1eaf2c8",
            ),
        },
    },
    {
        "id": "long_white_tiles",
        "category": "white_laminate_tiles",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/long_white_tiles/long_white_tiles_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/long_white_tiles/long_white_tiles_diff_1k.jpg",
                "49f7e4c3a0afd9a8ca3df5ac75747353",
            ),
            "rough": (
                "textures/long_white_tiles/long_white_tiles_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/long_white_tiles/long_white_tiles_rough_1k.jpg",
                "d271d3837f7b6e9db9c3a565ff57c290",
            ),
            "nor_gl": (
                "textures/long_white_tiles/long_white_tiles_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/long_white_tiles/long_white_tiles_nor_gl_1k.jpg",
                "7837ef3d13258d6ee2bf9ee928d48152",
            ),
        },
    },
    # Contrasting wood/slate/granite/laminate counters
    {
        "id": "wood_table_001",
        "category": "warm_wood_desk",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/wood_table_001/wood_table_001_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/wood_table_001/wood_table_001_diff_1k.jpg",
                "56652a7339b16a76afad20d3585f66ea",
            ),
            "rough": (
                "textures/wood_table_001/wood_table_001_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/wood_table_001/wood_table_001_rough_1k.jpg",
                "05b60bd20a1cc4355c5d73a99b245d44",
            ),
            "nor_gl": (
                "textures/wood_table_001/wood_table_001_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/wood_table_001/wood_table_001_nor_gl_1k.jpg",
                "6360e09967add8baecaa5ecc55fb5e03",
            ),
        },
    },
    {
        "id": "slate_floor_02",
        "category": "dark_slate",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/slate_floor_02/slate_floor_02_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/slate_floor_02/slate_floor_02_diff_1k.jpg",
                "5a59972c473632672d9761f5c998654a",
            ),
            "rough": (
                "textures/slate_floor_02/slate_floor_02_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/slate_floor_02/slate_floor_02_rough_1k.jpg",
                "1acce3e473acba7d4904ca8f3ad29b3a",
            ),
            "nor_gl": (
                "textures/slate_floor_02/slate_floor_02_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/slate_floor_02/slate_floor_02_nor_gl_1k.jpg",
                "ad1f38146dece8d8dba321eb4273ae46",
            ),
        },
    },
    {
        "id": "american_walnut_veneer",
        "category": "dark_wood",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/american_walnut_veneer/american_walnut_veneer_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/american_walnut_veneer/american_walnut_veneer_diff_1k.jpg",
                "748b39ed2ba9dce314104055f18837f0",
            ),
            "rough": (
                "textures/american_walnut_veneer/american_walnut_veneer_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/american_walnut_veneer/american_walnut_veneer_rough_1k.jpg",
                "d9fa24afc4790122e9ba3c535af8b615",
            ),
            "nor_gl": (
                "textures/american_walnut_veneer/american_walnut_veneer_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/american_walnut_veneer/american_walnut_veneer_nor_gl_1k.jpg",
                "4bd673f87d8aef1fcce85625d748fa0e",
            ),
        },
    },
    {
        "id": "granite_tile_03",
        "category": "granite_counter",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/granite_tile_03/granite_tile_03_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/granite_tile_03/granite_tile_03_diff_1k.jpg",
                "00d37a8ed649c60d5d9f3f6d740e3bfb",
            ),
            "rough": (
                "textures/granite_tile_03/granite_tile_03_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/granite_tile_03/granite_tile_03_rough_1k.jpg",
                "7c5fc2113bea1833f2432138f620332e",
            ),
            "nor_gl": (
                "textures/granite_tile_03/granite_tile_03_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/granite_tile_03/granite_tile_03_nor_gl_1k.jpg",
                "446391b39eec599447a4ab8b9ca35eaf",
            ),
        },
    },
    {
        "id": "laminate_floor_02",
        "category": "medium_laminate",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
        "maps": {
            "diff": (
                "textures/laminate_floor_02/laminate_floor_02_diff_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/laminate_floor_02/laminate_floor_02_diff_1k.jpg",
                "34ab81c5882c1083028ffa71d40fe44d",
            ),
            "rough": (
                "textures/laminate_floor_02/laminate_floor_02_rough_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/laminate_floor_02/laminate_floor_02_rough_1k.jpg",
                "6ef14a4d438a44103689739248ef50b7",
            ),
            "nor_gl": (
                "textures/laminate_floor_02/laminate_floor_02_nor_gl_1k.jpg",
                "https://dl.polyhaven.org/file/ph-assets/Textures/jpg/1k/laminate_floor_02/laminate_floor_02_nor_gl_1k.jpg",
                "40f4b1e4a5cafbd3bd1b02e8367cf3b1",
            ),
        },
    },
]

POLYHAVEN_2K_HDRI_MD5: dict[str, str] = {
    "photo_studio_01": "f00538a101775f76b3f2e96304e8311e",
    "white_home_studio": "1850b3d1e0b204e2dc43c54f4817fa4c",
    "reading_room": "df19e8658b7d83caba3041de29c5be04",
    "unfinished_office": "4d2da2de6f24b670226a794221a51f47",
    "studio_small_03": "ec6591c2a18e9bbb27206b99b28dade5",
    "brown_photostudio_02": "15f9d0a5bde4a67e0b7d266f07bc166c",
}

POLYHAVEN_2K_TEXTURE_MD5: dict[str, dict[str, str]] = {
    "marble_01": {
        "diff": "4eeefea16242cecb3b429ac0c8f88740",
        "rough": "c4cf0375d84277c6020bf230823efdcc",
        "nor_gl": "f25efb0b61ec7ac183b3b0f4d032ed17",
    },
    "white_plaster_02": {
        "diff": "35f9c96c16aa0d934da7884b232f6d07",
        "rough": "47f989e9fd3e69e667244ff4b9f406f8",
        "nor_gl": "a9fa643c4a200686ad89598b545b2adc",
    },
    "white_maple_veneer": {
        "diff": "3a4572664bea18b46c801d04ff82f2b2",
        "rough": "7f25e842a72ddcf8658a0913ffcab7d4",
        "nor_gl": "a61302105f0631a55b5bf13b68ac7599",
    },
    "rough_linen": {
        "diff": "1287d4d1183c511e4adc55b8d006d763",
        "rough": "fb70674c782d6bead54c8baaae2b77db",
        "nor_gl": "facad45539d3011e197bd87562ba1679",
    },
    "long_white_tiles": {
        "diff": "5bbacf1598466e2e6f56e8a44c5f734b",
        "rough": "f864ca86bf492eaaf578bc3fb10991af",
        "nor_gl": "e72a483dab9f34be6aeacf1215a83401",
    },
    "wood_table_001": {
        "diff": "a36483628b915dabf82961ab2a62a85c",
        "rough": "a291ec6bc35b9827175cdd1592c62e03",
        "nor_gl": "50dbc9fe086df00f6bce819eae6091d1",
    },
    "slate_floor_02": {
        "diff": "c2a00cf51275bae05d1b30a58661ab2a",
        "rough": "1b86129055c54c21603417a237e227da",
        "nor_gl": "89c3ffb515135649dacff0621018c26b",
    },
    "american_walnut_veneer": {
        "diff": "c3db17b94fbd90a079a8bdc915cd5960",
        "rough": "e9319bd840c79e64a043e299f2550ece",
        "nor_gl": "a123f7e5b035243d77d453cd402fe78c",
    },
    "granite_tile_03": {
        "diff": "2152bc995a6567c2a223490de2964c61",
        "rough": "ce9db38d1b730cffae8ffb49c023380d",
        "nor_gl": "87b9e70a34011dc112031aeba850c94b",
    },
    "laminate_floor_02": {
        "diff": "e106d121c9abb78f80e72cb5bd003295",
        "rough": "06663cee617c49b117e0e9466fd1486d",
        "nor_gl": "ef2dc661cf7a24fa1c2577fd10754014",
    },
}

# Clean-room CC0-1.0 Wave-B2 expansion catalog (Poly Haven public API IDs).
# Hashes are intentionally NOT fabricated here; run `--sync-catalog --res <1k|2k>` with network
# access to verify upstream Poly Haven CC0-1.0 metadata, download, verify MD5, and write pinned
# `cc0_assets_expanded_<res>.json` + `cc0_assets_expanded_<res>.sha256` manifests.
POLYHAVEN_EXPANSION_HDRIS: list[dict[str, str]] = [
    {"id": "small_empty_room_3", "spdx": "CC0-1.0"},
    {"id": "hospital_room", "spdx": "CC0-1.0"},
    {"id": "modern_buildings_2", "spdx": "CC0-1.0"},
    {"id": "peppermint_powerplant_2", "spdx": "CC0-1.0"},
    {"id": "studio_small_08", "spdx": "CC0-1.0"},
    {"id": "studio_small_09", "spdx": "CC0-1.0"},
    {"id": "indoor_pool", "spdx": "CC0-1.0"},
    {"id": "artist_workshop", "spdx": "CC0-1.0"},
    {"id": "empty_warehouse_01", "spdx": "CC0-1.0"},
    {"id": "entrance_hall", "spdx": "CC0-1.0"},
    {"id": "hotel_room", "spdx": "CC0-1.0"},
    {"id": "art_studio", "spdx": "CC0-1.0"},
    {"id": "music_hall_01", "spdx": "CC0-1.0"},
    {"id": "rooitou_park", "spdx": "CC0-1.0"},
]

POLYHAVEN_EXPANSION_TEXTURES: list[dict[str, Any]] = [
    # >= 45% white-on-white / light-surface hard negatives (9 of 20)
    {
        "id": "plaster_grey_04",
        "category": "light_plaster",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "painted_plaster_wall",
        "category": "white_painted_wall",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "beige_wall_001",
        "category": "offwhite_desk",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "white_rough_plaster",
        "category": "white_matte_counter",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "concrete_wall_008",
        "category": "pale_concrete",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "fabric_pattern_07",
        "category": "light_tablecloth",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "beige_wall_002",
        "category": "cream_desk",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "leather_white",
        "category": "white_leather_mat",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    {
        "id": "white_stucco",
        "category": "white_stucco_surface",
        "is_white_negative": True,
        "spdx": "CC0-1.0",
    },
    # Contrasting woods, metals, fabrics, and stone desks (11 of 20)
    {"id": "oak_veneer_01", "category": "oak_desk", "is_white_negative": False, "spdx": "CC0-1.0"},
    {"id": "dark_wood", "category": "espresso_wood", "is_white_negative": False, "spdx": "CC0-1.0"},
    {"id": "wood_planks", "category": "rustic_wood", "is_white_negative": False, "spdx": "CC0-1.0"},
    {"id": "plywood", "category": "plywood_bench", "is_white_negative": False, "spdx": "CC0-1.0"},
    {
        "id": "denim_fabric",
        "category": "patterned_cloth",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "leather_red_02",
        "category": "desk_blotter",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "brown_leather",
        "category": "leather_mat",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "asphalt_02",
        "category": "dark_matte_surface",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "corrugated_iron",
        "category": "metal_workbench",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "green_metal_rust",
        "category": "painted_metal_desk",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
    {
        "id": "fine_grained_wood",
        "category": "cherry_wood_desk",
        "is_white_negative": False,
        "spdx": "CC0-1.0",
    },
]

POLYHAVEN_API_BASE = "https://api.polyhaven.com"
