# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Generated fixed-output metadata for the eagerly installed rolling agent
# compatibility window. Refresh this file from the vendor release APIs whenever
# scripts/discover-agent-versions.py reports a new release.
{
  # The oldest Claude Code the current Anthropic models accept. The API
  # rejects an older client outright: on claude-opus-5-5, 2.1.272 got
  # "API Error: 400 Claude Code 2.1.272 does not support this model; version
  # 2.1.280 or newer is required" (fleet, 2026-11-02). The dev shell puts
  # `claude-code-default` ahead of the user's own `claude` on PATH and every
  # packaged claude-agent-acp adapter wraps it, so a default below this floor
  # breaks every session that picks it up. Raise the floor when a newer model
  # raises it; `checks.<system>.claude-code-default-floor` and the assertion
  # on `claude-code-default-package` (nix/package-sets/tools.nix) refuse a
  # default below it. Not touched by scripts/update-agent-versions.py.
  claude-code-minimum = "2.1.280";
  claude-code-default = "2.1.322";
  claude-code = [
    "2.1.140"
    "2.1.141"
    "2.1.142"
    "2.1.143"
    "2.1.144"
    "2.1.145"
    "2.1.146"
    "2.1.147"
    "2.1.148"
    "2.1.149"
    "2.1.260"
    "2.1.261"
    "2.1.263"
    "2.1.265"
    "2.1.266"
    "2.1.267"
    "2.1.268"
    "2.1.269"
    "2.1.270"
    "2.1.271"
    "2.1.272"
    "2.1.273"
    "2.1.274"
    "2.1.275"
    "2.1.276"
    "2.1.277"
    "2.1.278"
    "2.1.280"
    "2.1.281"
    "2.1.282"
    "2.1.283"
    "2.1.284"
    "2.1.285"
    "2.1.286"
    "2.1.287"
    "2.1.288"
    "2.1.289"
    "2.1.290"
    "2.1.291"
    "2.1.292"
    "2.1.293"
    "2.1.294"
    "2.1.295"
    "2.1.296"
    "2.1.299"
    "2.1.300"
    "2.1.301"
    "2.1.302"
    "2.1.303"
    "2.1.304"
    "2.1.305"
    "2.1.306"
    "2.1.307"
    "2.1.308"
    "2.1.309"
    "2.1.310"
    "2.1.311"
    "2.1.312"
    "2.1.314"
    "2.1.316"
    "2.1.322"
  ];

  claude-code-sha256 = {
    "2.1.140" = {
      "darwin-arm64" = "087ce732fb79658cd3e828cc377291dc56835fc5318cd519123b0880a09149c0";
      "darwin-x64" = "2616b1e775ec0520228cd99135d07ef99e4b93b4532a03ef019e0a8e81cc7729";
      "linux-arm64" = "0ec6fc062e99aa95a6edbb5308a563262d27a0772b107d01d4fa61110fb44472";
      "linux-x64" = "807a5d6ca063f5e03e4b7283934036a3122723b28c28e1a6978e98cf2d43d0b5";
    };
    "2.1.141" = {
      "darwin-arm64" = "31ac95bb19a33b1d0cddd3f3ff594bf8bfd2be5051cd2af7867109641cab705e";
      "darwin-x64" = "fa9000fdf4a522fcaf30ea283555aca2ba5d0e76cdb8842154b7735b558c7c25";
      "linux-arm64" = "dc931e24f62afbadc8dc68115278b08493825a3ed1ea753d587077181a6cc63b";
      "linux-x64" = "832be26e8f15b2ae99e520a22b034fc4bfad1cb5b84de6b706487072c56bb42e";
    };
    "2.1.142" = {
      "darwin-arm64" = "772021afa051160b97e04d379738df84d4cacd311e8c199a325fb013b3eaa448";
      "darwin-x64" = "d00bc6fb38d0837ce811cc862a3b6822795b33dbce8361703b1e5e903bd240fd";
      "linux-arm64" = "767b13fc28763ca9d663b00f90e501f134b356f1b72dcf0eea59b7e3bed86411";
      "linux-x64" = "1249a1dadfe2d48f320bd4e1b657a1a0d82435da76deb11ce509822407cf24ec";
    };
    "2.1.143" = {
      "darwin-arm64" = "2701c6cfd68483f8faf0316a1ba6481a1455a90645ada179f0c48d8c36d722ef";
      "darwin-x64" = "bc8ff4ce02b765a033808fb596f9522306cbe5c50d21344ed8752c08966f362c";
      "linux-arm64" = "32e8edc4a5c3c41d18607c75d1b8e7bec643330c03e266be46ac3b41a446c4eb";
      "linux-x64" = "f75fdc3ff9d9cd494b86192f9e349b5c5c6d3970ed4d5cd5c7b330c5a2b1dcc4";
    };
    "2.1.144" = {
      "darwin-arm64" = "9886baa4ec4c455f86108464f121732193ee76e5dfceb031005f59f31276a5df";
      "darwin-x64" = "d225c07b713615ceda54cebcfb6280942b113c64dccbaa114b12204e917087f8";
      "linux-arm64" = "c8ccccbfce12d684588bd3af366394132f614dcf3c86beb2066f86bde2704513";
      "linux-x64" = "147480774472e5720fd5e83617b3e9299344e7213efa84c326b25bd5a0f20b4e";
    };
    "2.1.145" = {
      "darwin-arm64" = "368dcd9709c85534f673071e7cc8eb5422bcff367fb9bdf5ce25d9619aab7ef5";
      "darwin-x64" = "c23dc566214279d0708f4212261f023d8e63d5af5aef91638ebfdc090b3e33de";
      "linux-arm64" = "75ad61d690d79440c82b5841444e1b42caae55736af37c97dd0e068ef20ce390";
      "linux-x64" = "b3ffbc12689bfe81389d6577787fcea4cab81bd3b6bba9b719e73770b62d720e";
    };
    "2.1.146" = {
      "darwin-arm64" = "b16f466a2213a04cecf1ad958201655148a49f42952134e6ae182257ccfc08f3";
      "darwin-x64" = "6bc14f45e28ea6c8c34220c88327bb72a38c5f978b9aa44d0cb34375cbf78837";
      "linux-arm64" = "af25334c7a2632a531b34e3f4c0d69763b997149d31d5f0d748e44813758806f";
      "linux-x64" = "825d5301380f1f5f466c5268de25a062927be658938fc1d630cfa02c521b8185";
    };
    "2.1.147" = {
      "darwin-arm64" = "94a81554195edc33c2587f106bfc2e301f450f52a05cbfaed8b20f6f0882697c";
      "darwin-x64" = "91f5a6364d8899860b20c348142fa66e18ee380e6d379b35e3d26b643603c612";
      "linux-arm64" = "c7b5b050f9a4cebdc1b369935d3f64078b587b869ae8789c06c437c559d6bb2b";
      "linux-x64" = "d3e134bf504d6ff7db68d0a6f2206c9a15a6d2f94053845116f3303b0a0d79d4";
    };
    "2.1.148" = {
      "darwin-arm64" = "f4a1860d3d9b01653dde4183e2f1216ca9e0c1a404dd63caa4edf07c904102aa";
      "darwin-x64" = "7c52d8419cc22b8355c6309d4542df32b3f245d1a7c3329a30797244ef3c4629";
      "linux-arm64" = "b53c29b1fe003372636048c16d57a74f1ca2c57d8413dd5b14e2ca77710823ed";
      "linux-x64" = "3b38836a1801a6397f8431c6a62b127ce47e3e9d103c1a700fca7f9c8ab5f8ac";
    };
    "2.1.149" = {
      "darwin-arm64" = "659d1a65cfd439bb43708fd1cfbe8346b59370a27f7f60f789e05f4604dee9a5";
      "darwin-x64" = "666a20a19d0119ced88dd386c3503700ee14f508c7ce3b0047277256a420226d";
      "linux-arm64" = "ab11cb6a2c43ef2dd1e68244b2dd470af07de163419a8b073a9b0e157ef64fc3";
      "linux-x64" = "2959c02a605a616fb39cfa23e2f76356b254699dfdd5e5e838fcfb0414e48984";
    };
    "2.1.260" = {
      "darwin-arm64" = "3c269f66801028823e24a63ced9fdd3988cb86cf85fccd9f03f87e463b9d3e3c";
      "darwin-x64" = "2d791b1bff2bc36419de09e1f2226c076b40b0717ee43108928938f622ea9b77";
      "linux-arm64" = "9811afb5f97224c2c5d3d0ee1e8c316117d298d5ec3e095d5ff0c1dd0e889ca5";
      "linux-x64" = "7a2fdc74b6836ea3d183f665b869f0ee3baebc9713cbebffe5838da4ea7bd82e";
    };
    "2.1.261" = {
      "darwin-arm64" = "5efecaff231b798be3c66def9be54183623b328b80eaef17f93c43987024e82a";
      "darwin-x64" = "2cbc002b32778bd70aa2e668ada920c54d9aacd91b71dbd5619c01ca148ae533";
      "linux-arm64" = "7bbed5a9b0fc2e4ec67bad3490d06ca91b86d6b037d47520b7898951757d1b8a";
      "linux-x64" = "4ae40dd1784e85753e742e09f267d29ecbb82890361ad3817d27560866d364a6";
    };
    "2.1.263" = {
      "darwin-arm64" = "ef5d2909c8af49f31ab6d5487e90316777bc2fac170adfe8160716caa8aaf4f9";
      "darwin-x64" = "a94a8b229fa85c3a316c6b4a35e0aa22bec1aabbd3d1422826ce1d10ddc88751";
      "linux-arm64" = "7d25d7c8ae6c6e009cc7dae4e817f674179fd31fb7761bcd56fee4c2902b4c03";
      "linux-x64" = "26d020351e8112f4006790f3cfce43b4c9df0c1bb1d0e542364d64151b81d5ba";
    };
    "2.1.265" = {
      "darwin-arm64" = "164b09eb800dedb9bb06304129fbf07743ab9db972ae07333ef4f18cde0cb8d5";
      "darwin-x64" = "42c267a37f3db40af9e453a315edf91d423cb96ad147353e2c187769931b1af8";
      "linux-arm64" = "fc1f75b115d6a398f6437df0e00142b073c23633b040618758a935f634427c88";
      "linux-x64" = "e14738e3a58d1fc6ccc23b9c919451b4846bc27074a3fb48db976a7d595bdeeb";
    };
    "2.1.266" = {
      "darwin-arm64" = "553d1b9e9e7068b275c0a783c7e139ff6503096f286e674c8c919379fb0eca62";
      "darwin-x64" = "e8010163be47e29681e768946865130482e82bb47b2c5e7d0f217bacd25b526d";
      "linux-arm64" = "6e44c5d3c97efaa1ee35ab8dd875a907681707e5cc4f6ca0da3d13a917bbcedb";
      "linux-x64" = "19842705e989393fce936804df6d2ab034860e24b8f8880357981d87ffd83fac";
    };
    "2.1.267" = {
      "darwin-arm64" = "a681f3008f0050029aeebcab3af51bb6a55ddeb625a3af3141a4416d43cd2558";
      "darwin-x64" = "071988cb2e5a4378d8543d78e0ff5f8ed1ecc5e113271774a0582ee74fb0ef79";
      "linux-arm64" = "226a4e009574044a18bf5495f127806b2a1bfcbf25b3c01608705fafee95fefb";
      "linux-x64" = "0399c793ff571d5946ef923d80b4f330d05ac4b6842a6b0775468f5d389403c0";
    };
    "2.1.268" = {
      "darwin-arm64" = "06a96d5423f83770f120859f1c58e60d7252cc4c122aa13043b7e7cd716bc76a";
      "darwin-x64" = "f94c0d5ab0ab79f28e8dc9129ae7c980c2c1af65f3ea67ee6e9256bed3da67e9";
      "linux-arm64" = "116fd031f939ef1e09edf170d62c489e1cc28ed6bfbda49f948773ba168c8f62";
      "linux-x64" = "9691a2b7bd796712ca8cffb8e32e54ff7fc45b662540233171a16a94a0425653";
    };
    "2.1.269" = {
      "darwin-arm64" = "c942e1228b93cb4d52183b3dfbc77f28264f35aa947acd9c0853d029164cf450";
      "darwin-x64" = "5a8c02f9ff48f1917b38e86d837114b8d5cbbf534ce72bc6aa106eb17eb3a90f";
      "linux-arm64" = "4c84a33adc34c60d4de3acd43cfe7c64ba966591e51587c04867b8d589021be4";
      "linux-x64" = "25e44883f54419569a3d739f38cbbdaebe83b09895da0f343e1b003710a4775b";
    };
    "2.1.270" = {
      "darwin-arm64" = "a506b6d970a4cf44f6abdb53a81ddcd5d3b0ce042a95c502fe9d1f946bdb8807";
      "darwin-x64" = "b3ee3237a019b8a5abb3008f1c7ddd46295a0e6e65ab94545a79c9b997dc8928";
      "linux-arm64" = "7bf9f33acc124df9abccf6f2366397a82a740378d535fa12d426fa77fdbc9946";
      "linux-x64" = "3a624a5a7cd79bbad4d32bd7db36f1197ecf458bc5bf1e2aed81834a01ad3ef0";
    };
    "2.1.271" = {
      "darwin-arm64" = "87d119eb46782a1369d79d6e8cc00557f1b51bc9db7a51bd01fa2f909d8fe3dc";
      "darwin-x64" = "98e796c311fd8c1d3ed40b408aff2aa48f8d2e19761fa98d3777187ad32fa9e5";
      "linux-arm64" = "daecf0a2fdae57c1603a937b60ea3e69b97750be6bce93cca5664d05a5ef50f5";
      "linux-x64" = "5e7b6fc24d0e124f68e99a0641c47b662945c6d197d768d7ad7a72cbf1897f58";
    };
    "2.1.272" = {
      "darwin-arm64" = "195e24e8e1f9bf46f1eaee72d434a33e18f9f5796f29a6348a00d16c5f8aee75";
      "darwin-x64" = "6377b8e95ecbf90fd6b91e543b3c23e1b23c9c968b2acb7ad460ce5573d3e41c";
      "linux-arm64" = "214a90efdd16ee0ea81132ffecced588dba394d178cc494f285ba04b5288c8de";
      "linux-x64" = "d81396a668eb76fbddb49a2a5841f1b5d7af96b4c1f6500ced92f2c988f5bcd4";
    };
    "2.1.273" = {
      "darwin-arm64" = "953e9880dbcb0b70f31c1f508de6a3fd389753d131688557fd992da9184693fb";
      "darwin-x64" = "2030ecf911e301e778b3c5a49068d6751384c830e48ea14f11eb61dd23622cee";
      "linux-arm64" = "103cfab4d6ae898b6af692336fb662ffcc607075cc6408892bd350b3f549ebee";
      "linux-x64" = "6c752e2cc7c110c9df15f26d8d134d438c5ae95dbd610efc1a308bf7f9c5f6c1";
    };
    "2.1.274" = {
      "darwin-arm64" = "3509913f9d1576316c8845b88837f8fd3bbbcf26625833ac82cfb6b8985da94a";
      "darwin-x64" = "b18e8c9d7666d8987a174ac65e0019f4ba6befa73d2f75c05cbe92e5093431eb";
      "linux-arm64" = "2db904daea17addff9de557ba26a725916888aa7b546e2c5dd989c20d9d49ab3";
      "linux-x64" = "15e2d05148f801b5774032faad87e624ecd172e9903288bda448b892eb58fa07";
    };
    "2.1.275" = {
      "darwin-arm64" = "1b8177fe49f2be5bacc75e89b5f88fa7454791283113ace16a453fe9171d179b";
      "darwin-x64" = "c8cd8e64eac92066e009b2d6189ecac20be0459f9b9d11f0c71e42e9cffd8127";
      "linux-arm64" = "efcefb7448c3d12a045b5c53e0fb4e8859ff99abe90d67f83900c4f0ffd517ed";
      "linux-x64" = "13586f3150a7ca1655f36e1dba759fb404e0f7cf7021d4a3dcd5e6f604e56156";
    };
    "2.1.276" = {
      "darwin-arm64" = "9de364db11a410d53cbbb0f6b1f18c66c90053efc9a63370072856d10db66329";
      "darwin-x64" = "cf0b4af7bce5d991a577d1150e86d45b7b83ef57cdb0384044ca54661ded24c6";
      "linux-arm64" = "e9ac3df956083645578a382ad64ec304468666e362c33bfdefd803cd6ff596b0";
      "linux-x64" = "8a56c8a14bd3cb246e2bdb7e60aefe0f609bff78c8bbcc5ea6b1817c111c6145";
    };
    "2.1.277" = {
      "darwin-arm64" = "73d6a2a55c46907e49bd8bb7608e134333bd71173351ee16ddce7d7db9914b9c";
      "darwin-x64" = "82b74d616e360cdff37dd1cecdf03e6bdfaa02411d914faac7af22a273a3132d";
      "linux-arm64" = "242c4d743beabc822edd8f247101bb800b4036c69e74b9e2a1adb120dfe46f5d";
      "linux-x64" = "722210f05ba494d8f6df69423c4d4f2960900f7a007d0532851c7a36e375cab7";
    };
    "2.1.278" = {
      "darwin-arm64" = "bd245662fb8a0e321b3bf133e930371d6563c387527885f30b2613aef3ba14d6";
      "darwin-x64" = "c522425e3d42275d2ac2238757ef8ba7f80d165a934044ec5a7a5fd7d7b9950b";
      "linux-arm64" = "7de6cab134e48321148e30182c98614118e8f4666819412bead45865190b34ed";
      "linux-x64" = "5c4735937844e84f8a93306e841a5b0e12252909b07870f789b190468da147ab";
    };
    "2.1.280" = {
      "darwin-arm64" = "387a5c5dcdbb815085edf0baf79591f9d8894efe922bceaf3d75b1b08055229d";
      "darwin-x64" = "c1d32d87630482250633208ab77855429b24010ae3086a7ff7539b57b93168d4";
      "linux-arm64" = "92f2b4fd05d0bdcf7b9a0d4e0ecef4a1e4b368b290cd8fd07cff9a50013f45a2";
      "linux-x64" = "1e08503dbdf3c2cb0d706d32f3408277388d1c76ef108673e8fe42c1b322925b";
    };
    "2.1.281" = {
      "darwin-arm64" = "a922981f6f3b55a251ef9f9dbaa0621a5f99cbcb5ca67f8a797476ccfc83f626";
      "darwin-x64" = "a9355cbb0d291ce948efcf61a6ef397401672f64fa5e5e67bca092fed6cd9088";
      "linux-arm64" = "dd27b36438a4fed1670cd29bad2fda6a73b628b6da55443e5c2f647fe6ed328f";
      "linux-x64" = "56fe3da88458465fb27d7e9299dddb3fead55750fb9c2de795f233b5eea6dce1";
    };
    "2.1.282" = {
      "darwin-arm64" = "fcfd837103965c64de34a6b9b94370d77a347ea71819715a27d5f0ef01775ea4";
      "darwin-x64" = "5c34b00b5c0f3862b76011015c334e91904c4593afea7a5451e00746ad7934c1";
      "linux-arm64" = "6764ffc39e9fed425a493ff61ea28506d1ba83996ce81a48d1177dbb393419c9";
      "linux-x64" = "3afe8535c0cc33f0e24f7b25dab7a1727b8b592196f8496a8bc302ba2161eed3";
    };
    "2.1.283" = {
      "darwin-arm64" = "d8cb1e5c79684cc12a8bfc813e3a2073406921b6245744b3009be3ab5651d21e";
      "darwin-x64" = "c896d2aee12ff4d95861033d9730d3d22dc19e4f32779134d3399ef3dfb0e77a";
      "linux-arm64" = "346d294f0103d6fc0de11ac953579b5c62dfa90698a4cfc486b6f927c615e697";
      "linux-x64" = "1859583ce32920595c61ef868bee52e1b1594f7486db209935e01f1e5e804ae2";
    };
    "2.1.284" = {
      "darwin-arm64" = "50a14c2f50f56668380fdda490167f1d3630d5cc18fb8aed3073c2c7ea7314fe";
      "darwin-x64" = "79441b868935a11ed0630b2ee59327eda9f6a93bb8d470bd6633c03df76d2135";
      "linux-arm64" = "3dd0f96d7ada463152d20300186f6cfc6ab94b57e218f49e3ac86db42ac695a6";
      "linux-x64" = "5cd90aabd83f8a15136c35aa37bb1d92b348993573316643dc3fe4e04afbf88f";
    };
    "2.1.285" = {
      "darwin-arm64" = "51f09bd1e021d9fa8a1864c179799bd37cb39962a937935c5cf6823398e86db4";
      "darwin-x64" = "24835f7ca4b4338c33ad21c98a3402d9c22f89b8055075d18828e97973844ec3";
      "linux-arm64" = "24fac77749bed3d91365d6b6915aa4b824e14318ecb6bc17adbc192f01c9173d";
      "linux-x64" = "33dad1ec615a2e08cc78b494f05c110e49916de2c79d78ec8799ebf46b233d29";
    };
    "2.1.286" = {
      "darwin-arm64" = "75e3016e9d2570767b08e43a7467d4817a4f149232c169ca295f2c95fef21433";
      "darwin-x64" = "53e6a936e89519d695230f9cc97943991286b72766674fba11bee845f0a7c047";
      "linux-arm64" = "0292fa22ac2fd43e16be9d0e511ddd8347280d6e0ebaca744ef5b27e05d8d0f8";
      "linux-x64" = "fe503f65c6289d59c23e5b21ae44f03583f997dd33a2cbfc75ab4f96fb8fc73f";
    };
    "2.1.287" = {
      "darwin-arm64" = "6eab8333fe2121553100d8f40bfada384a3e989b94f947e18ba6677a6fcb41ea";
      "darwin-x64" = "f1863213e4f55aaadc2e6ee617f934ada29930e5de4c5e5f8f9e34a0d594fdd7";
      "linux-arm64" = "e4daf793d1e74fb0d9874dd09e98690bbfd7be515f78a87fd05b9e2b4bb33b03";
      "linux-x64" = "3920489a5109cff5786a1a392c25277408ff22bc796d5edb9c16a60e5a1718f0";
    };
    "2.1.288" = {
      "darwin-arm64" = "bbe93063f7a0879a1021b2891e5c9354e5b3b98433e32efe6750f7710afed750";
      "darwin-x64" = "946acab03a55b60e2016e30964c48b96ef6673cb5da684383f4835da410eede0";
      "linux-arm64" = "359ab6a058fcde9741dff54979a212fd134cdf8e8cfc2f8de02bc350b9e2b9d5";
      "linux-x64" = "0298068b686e7fdbaf9402a7a587bb7f49c0b0e084de09f69145a0719207640c";
    };
    "2.1.289" = {
      "darwin-arm64" = "03d66745e3bb69ec727d66023696f3820bc0a00a8a5ba725eb6706d0c67cbe69";
      "darwin-x64" = "358aa0e31666c48b2340ad9fa4003436105086ca12e1ecd4c5266d18598c2f7f";
      "linux-arm64" = "d100d5e41dcbee220c80d3a3099292e4b5a508b57cafd181856efedf29f84f28";
      "linux-x64" = "a186b99e4a9c88366cd49df2f7dad56c61fc306ef0140b19ee64b7c42a8d1348";
    };
    "2.1.290" = {
      "darwin-arm64" = "b8412a3826b2dc8ecb1c0605970c28dea28355de5faa740407dd881acdd40237";
      "darwin-x64" = "c3b1cb200701ce02fd5000cad06cdfab9858773a03ffc9c6483a2f35eae0c358";
      "linux-arm64" = "24c31a685e363190c165353f10b4e8434fd22647c1dd76eb6d2a05634eb60b95";
      "linux-x64" = "ea38ee1a1f946eea9bc6e97fb912dbe71fc379b25cc605d91b308afa1ca08be7";
    };
    "2.1.291" = {
      "darwin-arm64" = "9a1d2ed6bb4421e8fc80c892c0413f293be3ee50ae3d7dda1a7622197a056690";
      "darwin-x64" = "223bf4de0e8f38cb254fc38f82fda09f9fcfd4e2aac62b59ef7e7f1960a45ddd";
      "linux-arm64" = "c18473a04cc4f077435d5d9081f09ebea46e699eb2825cea64741c4bccb87647";
      "linux-x64" = "078fad28d0297c9a25d306b635b2d8816c6839347520f29eb54ffea5d56142fb";
    };
    "2.1.292" = {
      "darwin-arm64" = "97a01e5bc74a199e67189435d0331ea3a24eac2e07db4b76d9148c5b0386138f";
      "darwin-x64" = "a9739a215728ce72435885fedb19d1317ee1ccec61e246fbfb3acaf01689c473";
      "linux-arm64" = "24caa9e6ff13bf227049a2626f1c816fc895023050f0ec3b12dbf14d897367e0";
      "linux-x64" = "a967e7b1d8b4e47ee421d5433027880347952b0c0857abf880e2c942a4ec93b3";
    };
    "2.1.293" = {
      "darwin-arm64" = "4e21122a227857da1178aca3299700c1fd7f2b77c93f12e73c2c76db796a105e";
      "darwin-x64" = "267af22d4eb187b8d65d1592e6fabf57b1df6c254913d5a6c5d8b956a02cd002";
      "linux-arm64" = "a43629e888f0a7d96c5e8de62abf44852433a7ff2481574688db3e5b6399491f";
      "linux-x64" = "8968405e26db478af44eabc4635ab5ca557057b702a54460a59c13e1b253e978";
    };
    "2.1.294" = {
      "darwin-arm64" = "def0d15e64dd7d89621f88d28214f885b1c38b0ddd69762fb8593e34915d6d53";
      "darwin-x64" = "b4f8a4a7a43b53ff1cd639d83bd070e8af8725d9cb51abd257a9c611ce6c7274";
      "linux-arm64" = "e5d2df19f30a6d63bf11188121f7edb2775249b57352a69269509a4b1496e763";
      "linux-x64" = "27122ca7b624f537546fbef35b80c66370d974ff258f3d9b10ac50bb8771f262";
    };
    "2.1.295" = {
      "darwin-arm64" = "0116ee2e0a513900b633d9951367f18747686478e2b462805b8c31609f047f70";
      "darwin-x64" = "a6066492288585a1ef5e482cb28ad22714ab12cd48e367c0cee988b00cff724c";
      "linux-arm64" = "cfb9dc1332fb6f92a683f835823e91b3179a803398ca7852cd2381a3cb1dea3b";
      "linux-x64" = "4503bfe11a6c7fcc1e0b39b5e0d347c04248f750b03b0977b3ad6b531fe6f358";
    };
    "2.1.296" = {
      "darwin-arm64" = "c9b5341637becbd423ddffc5b254afb645682a3868cb708bbc6cc0e7bb419937";
      "darwin-x64" = "a6bf4f30be241053a923f3820ad23c5991d2f5ac2935b3a8dd64da218d9cc603";
      "linux-arm64" = "f1f6e96e0d8342b9dbf41d7e88255397a6a52ce3d8736ad6a4c6b59c9b62fefa";
      "linux-x64" = "24972e3bc859fab2b46ed4c1e51f7d6130f06d3bd550811a114640de3370d0de";
    };
    "2.1.299" = {
      "darwin-arm64" = "ba5ab7b8c195fa03ab8d5bf3915c76153b576a2c40e79a5c46e265e7ed9744b3";
      "darwin-x64" = "099dcc53dabbbefabed8926dab25b0318775c175a7c87bb6ba6c54fde9f8ece2";
      "linux-arm64" = "4cd5ab006b49dc12a247fed4dbc42a925ad1aea1e711d9aa24587d285ee87c2f";
      "linux-x64" = "2d894a4b1bfaaa9aab72aeff7803e3c73bc2510f279a171f6b8f59f72d17d077";
    };
    "2.1.300" = {
      "darwin-arm64" = "475517caa611e3318a2f298fa071287ec98955538df78c58f709ecc01e5ae2d3";
      "darwin-x64" = "5824fc36863e70bbd070491bb9359e217d3f17b38c45697c085b31a3a67356b3";
      "linux-arm64" = "ae2295ae2da156936bf5831ab01971ce924d0c9a0af174e28d96fffa8d5fa0a6";
      "linux-x64" = "674deba0bba9aee479f4503c438b49303b6fdd304b9a471b14977aaec5215453";
    };
    "2.1.301" = {
      "darwin-arm64" = "1f04c69e1c24e4d0a716a863af0aad8fc64d49a499334c29701f073700276b99";
      "darwin-x64" = "3439427bfce962fddcf557c5a058ca914fa63e06fee894f8e12a3f10e04d1871";
      "linux-arm64" = "1e119036a802d359ba5f9886428e031586e8796f7a858d5a8ee179ac7b8604f0";
      "linux-x64" = "bc1aad9982c7b59c7d889ff92595d61cf46e0a6eae074cb551d932a989bcd222";
    };
    "2.1.302" = {
      "darwin-arm64" = "5262ce9de86243fed0d21edc39b271555d56780d0112e2b194439fe1c6662d37";
      "darwin-x64" = "b9a913114f42870ec8e38848c88c855d73f73187871ec2e1ad05bbe54029d9ac";
      "linux-arm64" = "2bd4f4e5ed5cb09955b490098f745321cb5491e7ea8c752ba1e3bb010cdadb10";
      "linux-x64" = "60d7eb7f12fbb28a52533fe8be5884097403562aa02dc73991a021c7067e29a5";
    };
    "2.1.303" = {
      "darwin-arm64" = "d2da3b003dc08b88b7230469014fe3e1dc6fe94bc8f648e89b34175d30269370";
      "darwin-x64" = "6c5d63b43568c5d60963d40f05b0087cb03ba44a90740d27adc505f4157806db";
      "linux-arm64" = "f384f49826336d4ac0484ac6ac9d8d16f64d244d186ce227cbd7cc088c03315d";
      "linux-x64" = "375988f457756524234695cf2d8f64ace99c5f68682e47ea24862a843c191450";
    };
    "2.1.304" = {
      "darwin-arm64" = "b9ac5374839f14abf3f1f45610637c332b5daee5ce0d1634726cef87aab78e6a";
      "darwin-x64" = "f2ae409b46b1bdc1dec7afa12c6a094ff64e7d4ca272ca09f69dd0080c846703";
      "linux-arm64" = "c487117526509ab6d2ee6013e14f181faf68d6d6afe6bb0d4b2b4a9feca5ecb3";
      "linux-x64" = "ea0f135784631619a7a409d07322ecec964f9cc4fd377508ed1ba3f141f27912";
    };
    "2.1.305" = {
      "darwin-arm64" = "ea3ea3c08d2a9634a4651e687fcf900d410c489bce2b00f22bd7352b91ba704f";
      "darwin-x64" = "af7ad8d6d8b1e49059988f6657d91bb8b9feac127bf8bec005c4c27d0093f153";
      "linux-arm64" = "5265a60217e667b75e126e887b49ac0f168ad8bb13c605c3e3df528519876dc0";
      "linux-x64" = "86cb722ab68348877dba7971e4d0c659919e05e6228c05e006e83da320e656ef";
    };
    "2.1.306" = {
      "darwin-arm64" = "b5d795b7760032d79954b55a9cd1876dcf3a8dc9608fd6bb9f618593f69fd44b";
      "darwin-x64" = "fc273f4caaeb11189bfed82251496728cf1e650563cb9b5f70d91ec6bec42c17";
      "linux-arm64" = "77d257d5e8b8730ec61d5a4992a8eb65550aaf9589f464988aa1a9684338d801";
      "linux-x64" = "520bc6c1f40af466bd03a278b5ae1af1a2938bc7de5b9e5cb15526da20d71cfe";
    };
    "2.1.307" = {
      "darwin-arm64" = "5b113a7752119470f1da419cb0e608af3361cae25b614216b13022093958fb2a";
      "darwin-x64" = "f569c691f072acf92d3e11ca46c8de34a267157f3c80f3a3e6b5267478f52dfe";
      "linux-arm64" = "1c67968ab8410c9644e2f4867167a0dab1a8c6c9de9cc83fe78449e5ae8a3633";
      "linux-x64" = "6021eb72d20d0682b720bdc63acd2a5cd2270895d1f10d9ca2a88cbfa7b9dd0e";
    };
    "2.1.308" = {
      "darwin-arm64" = "ca923c86ac84b30574a82331a05b6e066c27477a926ceaffe46a845a33e4dd37";
      "darwin-x64" = "9a0bc140f5fb06e6366624d770371ef290e6731d1e84c4def5daf4df946d1b59";
      "linux-arm64" = "fdd22e6cbb734d580f5664c48df4294eeec850218ff07f186f9af30426396ee1";
      "linux-x64" = "356733f185fa988e6bf3aa9a555269fdd167982a2e2a80d3c8a78037bb92ad58";
    };
    "2.1.309" = {
      "darwin-arm64" = "5eadc0009cdcdbc0d06e58110d7b2baf88ced6088b1c33a60a21217fe410619c";
      "darwin-x64" = "200e0d775ae55c040db3bb8db8de3e22efcddbd7e0abff5ab50dd10f6853425d";
      "linux-arm64" = "9796dd26899337f687739a0b39a7353b639f062a3436a7b941fcf19a1b757a9b";
      "linux-x64" = "4d704a8aecbe038affa3000f498ae17c1b4f753add8facb8764120affc99b658";
    };
    "2.1.310" = {
      "darwin-arm64" = "ffb64331bc0ee1b69efb7c2c428bd3ab516bc31b75bf60886b356c97c1c25ffd";
      "darwin-x64" = "28fdbed5a84ef7d4205b5751c7f021e79151c4e319c4a401e48fe6aae86bbb39";
      "linux-arm64" = "9c64d9a7442436b65fcd7cc02c1aa0051bb5a7041e7788576ed3b5f29c447d54";
      "linux-x64" = "b73676430af12f97316a798b8371f81d640f90a58bdcb8f3ce56a835bb47df56";
    };
    "2.1.311" = {
      "darwin-arm64" = "85d8c08707fcfd1e78ffa0204eefbc6ec9e4fe22f375fb2767ef85d957ed3161";
      "darwin-x64" = "d34e1cb82015b050471a97574aa6ea6f698ecf3a97a61c980961f43ad9f838f5";
      "linux-arm64" = "2e2496c9a8065df93acb0fca2d341f59a6b8777649b2e025ab8c9bcd5eef61f3";
      "linux-x64" = "86dc1fcc69498159eaf15f446613e847010f9036bfbbdffd4c49350be8489ada";
    };
    "2.1.312" = {
      "darwin-arm64" = "6b5ec691195e551b02c41df9f7d723f4ea61eaa03c2df90acefe3736f1aeb620";
      "darwin-x64" = "9534770e162cfd6e39301d9ab775affce214df032a68484085bdbab966a7f8cf";
      "linux-arm64" = "dc4af28917455e009d26704b82a438353a06149e825b6cdf782908b2d28661f5";
      "linux-x64" = "4f4178ce41d83e23341ebfbaecdbcf8ea6bf7baea0690025abe49eeec3a5d01d";
    };
    "2.1.314" = {
      "darwin-arm64" = "21d6e7b9a6f07b4cfcb7df13760b3b72aa25e084e13a5354413382987ba832ed";
      "darwin-x64" = "404779a308a358ecec8b25c8bccf0ce79a94cf261d12cb74065518d189c174f8";
      "linux-arm64" = "a66c0a8f5d0c87a439953d797985192bbcbaefbce2e0d7b2eaa8df30ef0f3ef2";
      "linux-x64" = "4487042b4c4f5d88d4568f68ae98aae0b1ffae58864cf57fb868641bc5f84594";
    };
    "2.1.316" = {
      "darwin-arm64" = "64c327e92b2c5e0f78c0a980c5a518121e1f0d140ca771ca5dd4488d1a2dcb3f";
      "darwin-x64" = "203d22fbafdab9f6b0cda962ec573e32ab970894c63b1dfb0409378f28b9c344";
      "linux-arm64" = "55cdb8e162d190432696ea54010e0fca2e18d06fa7a7127fd563b9ffd4f22624";
      "linux-x64" = "fd13c70000fec3f2116dfbcbb6121210b4a29328bf0e46210a59dd594a67d824";
    };
    "2.1.322" = {
      "darwin-arm64" = "a9d237949db816a0b7afd88a9a8e1df36b3a597a30f5a41d1c0539eb180a3450";
      "darwin-x64" = "b513d15117cbf1bb05095dab41963fd394ff40de1fa99dcc6d7d1033bf292e9b";
      "linux-arm64" = "f220ca50ea4f3222043ff83cc224a1262e0196e9897acc0871efa94235b0c1fd";
      "linux-x64" = "bfb3703ad5380242328459bc62ada4bde8ae7ba57c6e1eeadb9c00e08874c478";
    };
  };

  # Must stay equal to `DIY_CODEX_VERSION` in
  # `scripts/windows-devenv/toolchain-versions.env`: both are the singular
  # "which Codex does a shell resolve" pin, and `scripts/agent_versions_common.py`
  # treats them as one decision. `2315a6a59` bumped the Windows side to 0.153.4
  # and left this one at 0.144.1; nothing compares the two, so the drift only
  # surfaced days later as an unexplained request-shape mismatch in
  # `native_tui_harness_tests`. Rolled forward here to match.
  codex-default = "0.154.0";
  codex = [
    "0.137.0"
    "0.138.0"
    "0.139.0"
    "0.140.0"
    "0.141.0"
    "0.142.0"
    "0.142.1"
    "0.142.2"
    "0.142.3"
    "0.142.4"
    "0.142.5"
    "0.143.0"
    "0.144.0"
    "0.144.1"
    "0.148.0"
    "0.149.0"
    "0.149.1"
    "0.150.0"
    "0.150.1"
    "0.151.0"
    "0.152.0"
    "0.152.1"
    "0.153.0"
    "0.153.1"
    "0.153.2"
    "0.153.3"
    "0.153.4"
    "0.154.0"
    "0.155.0"
    "0.155.1"
    "0.156.0"
    "0.156.1"
    "0.157.0"
    "0.157.1"
    "0.158.0"
    "0.159.0"
    "0.159.1"
    "0.159.2"
    "0.159.3"
  ];

  codex-sources = {
    "0.137.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "628d2278b1fa2a467452635f2fd5aaeee98de4a94f2af06031e4790da6844046";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "32206ff8e4edb3422832b24d25a521246e4478b67bab2ec63bee632fdf94b306";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "1b9cae96e27f5da2752054a5bba9204d486939ea60c65df4ba4a638458734bda";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "d96e88313b95597e9cbb8704f6db16dbb81c07142b08cfb628479ab433696931";
      };
    };
    "0.138.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "cc39c15cf2f8ba6d64e4389a600200c554deaa74f39eba49e4dbcb2f753f4a45";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "39a78a1f101980370afd8f83f810261abc18ed24b44a975d1b16802bc2c4b27c";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "b8e906edfbc1aae008b9c58f7662666a2c91a587c2cbc91196a0f62fc510235c";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "3030eda399cc88ed8ec3c2806163dd7bdc7390292347e50d8fe05381a82e15df";
      };
    };
    "0.139.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "c28344255844d83a728c084c2d9e21e168b5d217f6049d3a9a36827903f16fdb";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "c8b52d7588977f6cd055112faa0f3e6b9ec764473bc1be8efa44f3c8f68d14bf";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "2b7407643e0e74c525d84347c9eecec4b3d275af0382142ac42216508bb0b2a2";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "12ebf70df41dc831061862912ab5e7eacdd112bb17e8ce9b2098cb3d92180081";
      };
    };
    "0.140.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "c81eaf1b4c9aee0e81e2b39dec1742a57b61be6c109f8811e7fcd41f55c2233d";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "2bd0edf75fd1451425736bae41470c3b800fe8eb372c194a668434f9526df9f0";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "ec6c804d415e42dd28cc6f8c6cb5238b00c9af4bfb58b63be55e26ec4ee576c0";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "48e591964d4bbaab7c0433daed41c65ea8f152fc0f1dd2334a42e3dd322a4906";
      };
    };
    "0.141.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "abdead5feebc259decaaec33465423bbb7904b3049fa28e92209cb924693c0f4";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "7b7398b93dd16a3123c87286e312a7942be3c13f9619fc587dfc05563fcbc888";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "8c9f31811d659fcc17c5f1a21bc0971984469c9e3a63c2b39b61cc7694f3a101";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "f1e2bf9fa0ba6eb82119d621b6b71bc38edd33c06dc2867b31a027052358957d";
      };
    };
    "0.142.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "daa4443c455f48143d750912fa0f91d7b9456fa52972f725bc1254ae9b5a3648";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "20141a58b1e077b23f0387e99afc3d76280ecd6c92ef68334344a0a379d29336";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "63fc9816f174ab4f713031e638201c49cfa7cc5f41a22b9db71010afa7e09892";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "2e3acb39a277ff11c314d832cfdd246faebeea26bf01aff8e9e10641e6dea801";
      };
    };
    "0.142.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "746326a70b185837c2660e501c3ba4543bf6e5250fd4f1a567fbc3854b518bed";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "4bc6942f35d78056df92322a4bfc8b70ebf0c1cfad5634f0e8fb7721d9f14131";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "025492824972846178a70af446594b3712a2e6f9f8abbae6dad668fd06defadc";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "20c616acfc3fb0d21f507ac14fb49da9426914a04eb0af857f8fd7ebf16f4e88";
      };
    };
    "0.142.2" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "264c15a63146176db0314c54728437c97b1121bb2617c426c06925d62b4454b3";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "294e810e754a5c687b09e76bf386238c9ef9fcb5852354bec063e7fa7d40d5a5";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "a889372f39fb3dec6e39f223339685a011d39bb5c49a81470d429b876dc86493";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "12c9005c8778e9f7623b17b77f3cbf56e8059809ac68027b3560c1a8139aa4e2";
      };
    };
    "0.142.3" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "c30315cb41d66d000fc9ad66735f4288d9ff0c7fe748f68f71abad702d72f832";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "b376494327fbb0d3c93dd752f3e73a1c221a4504bbfe345a8420bdf8f0bd3f4a";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "d4bb18793cd53902593ddb92c409f262c05dc80e4235f865ede2378ba15a1dd1";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "f96813f41692b4d8ae44d0812165a2fcc429196eb3481f6bc221afdec96a17f8";
      };
    };
    "0.142.4" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "a292c7d2a27fa376b0ae8cef0161b6b73fe4b9ed7f2baa73d876262fdb30c81d";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "f1d47cbda3edba9346813d5c14e27cc2c3280d9cb7661538c8fd0de1db806f0a";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "a546ee05915313fea340f8315b54f43d077f4390afbb5af2de944d48013d447f";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "f0ac43751c6d3b29a973a860a8de528ad79cb20cc1296611930a3d5c91ddef95";
      };
    };
    "0.142.5" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "7156b19962735c9cfb555cdd7babe8c40e7976881f8712b781199219d2e3a707";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "3969a3332b5fe3f1df6abd23714e6d901160447524eeb78ea12291abc87b3960";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "b18c75c49645918fae23beba0ab41c05f07941601510a2451ba97fe519573c38";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "cb933ec3cb61bf4b5fc88eecf5e6149829faa6172535b6ef0afb0154beb4aab8";
      };
    };
    "0.143.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "7df2384f037519dff7dbf4252e60913a5c1c7fdb66c1467c9125b2b2d3594a86";
        code-mode-host-sha256 = "159ed602dad5c5ded277dd05274f4fa0b735ef02a31b1b40c2fc46f9bab7791b";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "f776ef1d5e5f03151dd6e6af94cc7b13e9b08c3c52bd60327692009b01dbfb4a";
        code-mode-host-sha256 = "b24b8fecf8ec57b46aca580794e2e8ade92c80ecc4205c3d34cc7469b5b45b7a";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "daec4cb18f3ad3e541e8986763e73019b3ddb726d1f8692e50ea5fa988c09d78";
        code-mode-host-sha256 = "7f56a19a7e3218f28277b1417868b1cb9d9911793a32c8ff5e37a3e1f3248ab1";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "d9dc731dc66e227b175b13c071be9ea126cc7672fcac8a87823da50b0d2b2ffe";
        code-mode-host-sha256 = "aa18fcef6efe9f9766f70db37d334c729f0ca09290760598e28bc9650faf16a8";
      };
    };
    "0.144.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "10e062320b2462425178976ca138d55c6082173899de4723085ddc6066b49284";
        code-mode-host-sha256 = "6cf9282430befe541369c7cb2804604a7f0dd9416f3a3241e3676db22022a246";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "bd9748c1cf7a755fdd7b73a90ca944640f7b01113872181db8a5e278902d2331";
        code-mode-host-sha256 = "6fd2b21d9737f90d9cd047da717d378e58009c0c069b5ecd4fb86ebcfef52d1f";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "c7c44a7950bdb555c743f5bb5f7ac3ec2ee7c311970effe92fd39e82eccc6b51";
        code-mode-host-sha256 = "2ab25695f61ac23a71e467425322a1f197ea52e9da9aa8e0cbc339d661c6d16a";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "725883fc20ab4af3072829aaa0edf6d12c216238f9f7315a6656b950fb05c8bb";
        code-mode-host-sha256 = "26d9c65c5a947c2bf489513ef7f81e027b0c96dc15e2781de6eed5e02a18993d";
      };
    };
    "0.144.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "88e72ac8bd30815f7d18e62dac333dc20ce3ad1cba94be1649a1977dd9bfdbb8";
        code-mode-host-sha256 = "00ada1cadcf4de913dd44721f26182ab03686a0456daeae324829fbaf50d2894";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "0ea72d21c794504342d5fe0d5d057b0221c0a42f4bdf4a48b95af243af2b0c0e";
        code-mode-host-sha256 = "8cfe0269058406648f5d593cbc65afbc1804ae3527256f0ef5590214aafbfd97";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "b9f8ef5f98e46ced4dbbd3756a4223e3ee299a457ff488a3305bea455da8b5b8";
        code-mode-host-sha256 = "0612614df9aa45c36c7463419fe3c46e7a1d37f4ced1be9c6e89cdcc34c058e7";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "84091ae20c65fcc7d4120db97d1bd57d7ff8df9c7609fb781c78c2ebbd4f5a28";
        code-mode-host-sha256 = "189addf0be16a8469540931c78a0d27675f64e05f659a65c7d558138383dd25f";
      };
    };
    "0.148.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "758916aa38efa7ad076a050830fcbef1a7ed6f41efae9c1cceaeef63e428fc2b";
        code-mode-host-sha256 = "10eaf562ecefee1b9f17fb609cd8f32b6f01876674555abd2ddb81962f3b5e34";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "54591772f242271f802f17b4dda6cecab29229ba71593e962e208549e0da1a3a";
        code-mode-host-sha256 = "a2ad5c6e8654c60b63aed172cb0e36cd0dead563cf2a0aec88cdcb5af484da50";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "410c6ae0c763eb39c6da17665e63f9aa4a98e6ee663d81f8e8b779c97cb175ac";
        code-mode-host-sha256 = "1c410fe4bb174949649efe05c150b1512fb4775d5874eb54b2edb624cf7513a4";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "1a36f762f6b3bef533bb86345ad9517661c2d84d53996a250cf2ca89d2cfee5a";
        code-mode-host-sha256 = "8e6e559b228fa61b18fb2c28c31ec02068751025bcce3f00cf63c79499d59829";
      };
    };
    "0.149.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "0cef4f9629af7b6bcc4b4de2adb63337d1e77a00a811e66281da5356e3e74fc6";
        code-mode-host-sha256 = "ed6a6a089c50e727ef1f0642ee7c0611ba611d76d72029316a0513be91bfb244";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "c78a75ffa4755b21fd9e05fb1b106360e31b4ba56ef083c0050811880b420e65";
        code-mode-host-sha256 = "1e9c8695fcd280d1ea039c662bd0f6393a202a7c583ffe9cc97d135e075d61fd";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "1cc3eb4c2fbab048c8afae0bebb1e54745f88d91e5249a448765d34a2a2ba9bb";
        code-mode-host-sha256 = "abf4a9a308d2c42e6fbb04a77704ac509c82cea5aa079848365be3fb65474b22";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "7368b2055ed02157fea2695bb9f5af3ee7b0e40c5a3bebc81dfc596704244cfd";
        code-mode-host-sha256 = "3600a45ac2b09fe3c995f4f49860131fea388b46c409c82a0266fc4d0342a04c";
      };
    };
    "0.149.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "ed60f475c6dda6044c2c00fd7f33273cc3f3f98900ccd1204bfdf2fe935f3405";
        code-mode-host-sha256 = "aae1c0c9459700a2e897adadd647351140ae7933ad73bd8d3af6505c69a4f3fd";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "85fe7a837eb739dd5e1cc59a9c95b7b682048e5aacdc261505bae768fb1288ef";
        code-mode-host-sha256 = "3a24bc342ea0e609e707f6211987d499c33c09a4f75891a94dd46bef8f7c5bbe";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "14df6802e39a956de994e844b90d51d8254bcc8057b6e66f0f3e3b8f7e2da5b0";
        code-mode-host-sha256 = "962e029df772b53cb977a0204ec4284d0c693207a25a491106e8294aae8dfa04";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "e24fb784c7d71140d67afb620f56e9137496cf7f6c9e19217fa3666dcf306278";
        code-mode-host-sha256 = "62fa2c3e5d4bc58720bd72b2ee2ab8636e1aaa9d8236ddae41a1cce628b59aeb";
      };
    };
    "0.150.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "6d29840eca659ed71ef8671f1065a3bd433aad56677309445da77183a1191588";
        code-mode-host-sha256 = "aa6fdf01a1ffaba91e4bd0bf470c39d5f0f58c0cb5aa12101800db96e7de535f";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "6f4d7d9d83f23fed2229c1796f5a2a5a838449722b80a3665eb4a6fcd042e455";
        code-mode-host-sha256 = "8f25f65877a11eaf25dace48461f0c82a7bbdfbd9e83282f340cc069077e5704";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "0eb7261686c33d4e294aba6f739b2fb20027b2bd407d180c1e075b8349908432";
        code-mode-host-sha256 = "2002b2201f1969843bed9caedeb3773f91043af33c25ddc30e06cac62ed89889";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "5e9c400a740ee42a009743699d0a78a9a456772b53ae8ff93b6381d559676fb2";
        code-mode-host-sha256 = "71fbad9f31bc070c2e95239dee741483e35da46f534de5933848e8d43104b920";
      };
    };
    "0.150.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "f66f1c45f1eda49d6a8aef86faee24121b0c8913cd9023f23ee44262606fc7b6";
        code-mode-host-sha256 = "0e342801dac30a050bb1930be2ede7940acf139d32092b43be7876556b27c1bf";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "d00bdeb113c2cb42b43fbe4916b681ab1405772ac38fc8ac7fa9cc0934d1d0aa";
        code-mode-host-sha256 = "a922bb4d420f58e6d9ab3f0fbe53757c8c2c9ec01cf96ae54d6cd84c3f6a8fdc";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "5bb1f75e1a1588845b4a31f2c98fb2b394be5c2a8d90a24a8ab0ebbae1169264";
        code-mode-host-sha256 = "cc934a8aa36dea77ad3096e025cbe7f2097f0083df902e7f3ed77dbf91fa6f9c";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "ab308870bc7fc048c23dc49d03f6b8af9ce7fc99b9da882d6688be7a90155c7a";
        code-mode-host-sha256 = "b47667846125cdf6dbc460c6fdc418afb2ef3926c54f4d999bbfbeb08dee4fc5";
      };
    };
    "0.151.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "6409e2c65994d294a92bc7330148ebc447ab23908bd7f5c71e718425a622c965";
        code-mode-host-sha256 = "9bab87888f9d7b32cecf46e5c3df1a0b7a810f44281c8ec0cf39534569dc16f2";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "40dd5b231d3946a8db3667e09740d2f78429070ffe0586cef6a681fb351f657e";
        code-mode-host-sha256 = "1f62e98ac1a6539dee0e11bbe5abc1635e25b706a6113b9f8917d548691cbc10";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "c1cf2baf375e261c1469381a52dc2c8fd05b6fb45cfff83fed0988fd6c5369b6";
        code-mode-host-sha256 = "15515396675737d947dcb370da0a5b258e6aea871446639b065ca004b843a498";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "605b4b183f22c645f5def63a5b7191767407fb66a6feaec4eaf10b5b7e0058f6";
        code-mode-host-sha256 = "332da68215f070321cb52ebe792ecce8dfd614d02ea5541309d0a5df01e14894";
      };
    };
    "0.152.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "5c9ae406c6f73c35e921308c7f5a3fac70528ac1ad5c3523e7ab432a2238afc1";
        code-mode-host-sha256 = "3d11bd4c70b8229ec4d70a31149003c419b18603b3256e0fdd5dae1667e0a7dc";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "ce8cc5c67459a09502fce94b80011db9fd3422d5fb23771be33c1aeaac633036";
        code-mode-host-sha256 = "86fdeabf19b5621826219c7e2f1304af67ccd61d350ea51cf244d34f25357b80";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "37da6b486503c8a42cc4604d2a3d80d388df896dd251e9225f4f3d49b08c2e8c";
        code-mode-host-sha256 = "134183c7f5bb2245ed4bb15cfcf00d1a64950adbdd089d33c003c8bcf13267e9";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "05f942d3d3c5b5acd9edad56ce2797b6fe72dbb1462b24e5c9bf7dcec9a28a11";
        code-mode-host-sha256 = "449cefe35b9f347e3fdbf121e816339b37825eb0bfee7de8298a0a61b6687cba";
      };
    };
    "0.152.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "8ddde1fcf5c9842e9baa09c7c108088bb22a39feb86e4344e45dc0986764b9d7";
        code-mode-host-sha256 = "9b1dddcb3e35c8c545cc7ea1858a07f7e1c54ff8e59ab26693adf897fbb35363";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "98cca497505c70f93b49d79bf7c41d1ea787c393b9187de914bcc85d7df89fe8";
        code-mode-host-sha256 = "de08ee883fa8bb2abb8933aeeda16f56f31558c6963f50708aea5f5a3c79ef76";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "b65f964600972a948b898f4782e316a741a1b81c044622aa6bdf37ca4525debc";
        code-mode-host-sha256 = "21c4a1afb132a5cf69aa1ac4262d50728ea73894f6fada11364e64c4887343f3";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "a0ed1b40b1d597b340f09ae00ecebc46670b06cb52aac315b9dc84fed0289fd0";
        code-mode-host-sha256 = "0f1a544d5c1e89aed769a91d8e63421eb8eef9db554e861ed90704126a4191ed";
      };
    };
    "0.153.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "8cdecd0b8ebe23f20eb373010fd91e9517977e840b68941ef6a646b409cb32e1";
        code-mode-host-sha256 = "85fdb0461636e9d5806fa200b4f000a5cd287456f366f6af4797a4c32d5d50e9";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "668309c7d7cc1ebee5f9b4485739f92fd5556b0805bd9f49a3479302b5f68adc";
        code-mode-host-sha256 = "c984956643d39207a23261804b3a893f85a3a52b928094b8df131905c4272ffc";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "cc2c0c365d4d51c18163bba93cce5b922836900ca867f5bcf89b0e714a952a53";
        code-mode-host-sha256 = "269d6006fb55c95f876454fc03ed3755c367c1c376b77a985d0029395a5a7736";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "35a82c153d83959de09c2cb84ac70ba69d05788aeeb08d4a95ca68e39f86680e";
        code-mode-host-sha256 = "2b817a495e35a53333e94b35af9ed879e180f9b28fd57ef15ace9a857ba86f2c";
      };
    };
    "0.153.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "818f3c65c6973ae54586ba52f8e37c7673f3f5b8e09c74858c19e25c74479226";
        code-mode-host-sha256 = "4a87aa89a198976ebc68a85017b36234edd1b126dfb63d94c10a20fcfab81479";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "1821baa9af627461481a763ffc86e3f74f961661fe89a6965c3036e16dbc4b22";
        code-mode-host-sha256 = "184db01f10f6a02dadf246b91440cc16d75a0bdb40ff491c496f88053889a922";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "7c26e9f6e424bf618c33ae8263f3b3a1c1cc32c82bfbfd5f27b6c81402618664";
        code-mode-host-sha256 = "25e2160818706e48c5115501d5986fb8c3e85ac72267f619c4944b5e1465cc40";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "08188cdec40c2909e84b39d84ed1ad00f03a9bfe0346fd422ef590fa7d23487f";
        code-mode-host-sha256 = "4539e106596e203c9f6eeaf20fe328a9751447d7d6561be259689ea0795f83b0";
      };
    };
    "0.153.2" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "91dfc270f0dfbaec16d814f1aa90d4f27e74dc9e3784e64006bef3b79fe9e09c";
        code-mode-host-sha256 = "3471e54a6141fbcbe94cec87d14370353667d40f350ef16faa005ebc1854300b";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "d84515df27b14255a1c4fe28827ba5975a095a514fe6755330e8dee5cc21ee7a";
        code-mode-host-sha256 = "e10587fd269ee445f7de00a7a77ea4c8a44ea9986562c0de2189c0b83f32f18b";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "878693f9b370320ea21793f99ea1f5687b7d9aa1f2c733de693d9ec0baa4e62a";
        code-mode-host-sha256 = "70fe485e6919a038b75f70be71aa5782a19a5f36ee85597301e90bd1c9bcbf07";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "e8cd1160071f725d2a10cab81073dd6818fc8b096372125d27ef6e66fdf0979e";
        code-mode-host-sha256 = "177a4507b9cc7f97f113ac034697b39f6a71a876a8bd508ff6d7f52f342ebe4a";
      };
    };
    "0.153.3" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "02cdcbd874c1616f2cab6f602580329de1b00b26bf216d384b348519a9b356cd";
        code-mode-host-sha256 = "3b27840499a829f24fdd90f3c7ab52cbacf1ed4240a34ee3a846b459c2200869";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "c619db0c38da110acf7dd7eb400cf8672f78b665a17fb9a555418cea4b74f218";
        code-mode-host-sha256 = "fad819757f6b9c255bc8e4e8d9f7d586201538c0cfbfb770814e8b1a293a29b0";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "68ff7eb22937de4f6b44a30d66ba893daf280d21347408ffbf2501a28136bf19";
        code-mode-host-sha256 = "1f44b98042fe2fb09aebef487c627b4b6db0d4db3aa516420dcdd51ec7a34ace";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "6ff9674bb00e14734c2748bc8788eab3cb6e5ac53ebde7e1e780b4ed7af48cba";
        code-mode-host-sha256 = "10ae633045d28d9d5dcd6aa75d849868e3ce9fea6ef4e669eb51d124c69aef53";
      };
    };
    "0.153.4" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "8cf911ea676523bfb2121ec561848d2aba564890ad536db4d8a3353f2b9850b1";
        code-mode-host-sha256 = "45a9b0fdf53b98b85a6bb91e175dd90e961328a7a14fb50a40902205199df1df";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "d69200f0bf841b1d1a07f80b80cf742a2e4fc2bab91ae8a44b1042f8e8ca9fa4";
        code-mode-host-sha256 = "2ffaebd0103d976232c358419a508859da862e128f3ca0bb071541346fbe3bf7";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "5cda6182bd94c3a30f2eb63a495489ebf7f691fddb14d70f48c6c1a5071b6cde";
        code-mode-host-sha256 = "d8047b8d33370d6090e729d27eb76de60a2686baa1c143c138c9b05dc70d813b";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "f479424eca092484dc40d87ae28c44f4cc40234a60045d6131e493800d814a30";
        code-mode-host-sha256 = "f95830a869590957664bbfc67bccb08773806b693670baf15908176f89b4cd31";
      };
    };
    "0.154.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "344310a0a591c1b192e04feff304321a69907c9498baaac331ca7e16ebcef9d7";
        code-mode-host-sha256 = "500ee2a02ea598ae519052e7d7d8e201d1db01986f30c214ef4143645dc86fad";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "1219c837d8f813b493a424c125c0038b5d9ca16279bc6d3fe6ce037a3e18a6e7";
        code-mode-host-sha256 = "a0fa6141e591f44dc2d86a589cfe797212317bfb9fa3a6c73131e4dbb93387fe";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "583b48df32804213bdcd338c2e5adb06b34340821fa757a726cc0a524fa33c27";
        code-mode-host-sha256 = "20aefa302c2022b496e32911bf954a5f76c7fd749c6bdb9fbd711e32b66dcbfa";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "d7e18b2597ae8f242f5f31ee9e90deef48dbc9edd634d9868fb6435d08c07f02";
        code-mode-host-sha256 = "a68df7cca23c6da7cde175677df7de61c73a234add1333a1254b86d641af01f7";
      };
    };
    "0.155.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "5a584b7cddc2a97083cada53f10f5bc4231526b7f64105f6a5bb82d01ccdba49";
        code-mode-host-sha256 = "3d751deef91b4526f086029c9395feb872abf7a717e45752ad1b33dcb387fa6b";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "cc84081b15284eea10c8b8d428818d1c8debdce5a7f0f4f5c04dfc7c72518174";
        code-mode-host-sha256 = "285d1c6fdacf9b500fe041c0a98b06cf58eb7ea35549554bcb2a0c04866ef49d";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "8b4a9c356916c515f7c93f918a01b8fa1371bcc9758addbfa723b85fbec5694b";
        code-mode-host-sha256 = "0ecd8e263468b520770c6dc6c9ebafeba3052c0c9796eabc5b0c469f77d5489b";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "e415cc3adb94ade16e8d44b4dd58a9201cc34b2ee51a5d6eddf2a3a00aecb6c0";
        code-mode-host-sha256 = "328c1bebe09fc727053794576efea353d3b18381ee8883f5283b37ae4a7854d4";
      };
    };
    "0.155.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "5e5a51470dce2423f9d96bd191d0bbc4cc0e2848a6833df5178eaf47a07a3768";
        code-mode-host-sha256 = "e8957108eebd70963b0906857ceb7f7a2b477d1972a7147041c625d4071b508a";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "ff22ad0bf28b8568dbfb28ef0ea64451fe5170fa0f9118bf764ca6cb24c27791";
        code-mode-host-sha256 = "4d1d2377a39842c13fa07c70e2ddd1592ff4edc4846cf32ce90df07f5568066a";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "d6c7e62fbd688d52ee04f3929d0613705d32a920a42db7a139e366eaf1f4a2d7";
        code-mode-host-sha256 = "516f2ed76d4ae96c2074d3c08f4576ed1bdc5c3a97e26734d7319de8b6861683";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "a0ef8b2debc3bf747e07b1a039354de31300ac0dcc2276498ba281470b5d9115";
        code-mode-host-sha256 = "9fd083743af55be818aceb351d371fb5136f5b6aa3938f167087373d27067b2d";
      };
    };
    "0.156.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "30dae0e553768a7bc564cf9c42d6e619d24e89565ebe6d1bc589e858ca202ac3";
        code-mode-host-sha256 = "77e47e9f00820566b2d6e25bfcc1890c1a6eb10a8a0b0a178dcc0b37127739ee";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "91d13633e483d483d4e6577e10fd12d313658cc9bc98816cc270e34b65dd1cb2";
        code-mode-host-sha256 = "1166a934f1b1e19050cc0f3851bbb9447ad9af0992b880838a5b378da259756c";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "77d17a672617a7fd3777ca9d2edffdc0ccd190907881bff3fb4aed4b214ac5a2";
        code-mode-host-sha256 = "d8265a45e207b341fd5e722628e199ac52dd35435a67cea3e5ea246420f8e6b0";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "3d49d9af25a5168cfc51e50e520ab238b23083c259ae7c14f89b007cb2545c7b";
        code-mode-host-sha256 = "8383c79b0b6b4f77f01a1ca548fe1d550ad96a6e91b9fc1180bb69a449cae53b";
      };
    };
    "0.156.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "2bd64af14dedd47795f2f6bfd5d125cf79199acc2c7ba222144e08127111a5ca";
        code-mode-host-sha256 = "2625d023e2b6e03d2bcc437a3e0e0831c25d3c722d2854638a8e74921ff79bd9";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "55e34586dee53720dd94451022632fffc9e3b55b24715acdd9453fd3566a54df";
        code-mode-host-sha256 = "fc968d9e7212d7fbb1e1546d2836f3b07c5f388109c05b8428c1f3f3091d7209";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "558e12aaa6dacb335ec47240bf9721db8a54746806d64f01185a403f44f79b72";
        code-mode-host-sha256 = "40198138b03798ffa8c0da4c827a8ca5896774ea104b7110c2a2c0c7560cbe94";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "aff46539a83aff86e3c62c592bce2c50d95391f9df289afaf03a50c01d14533d";
        code-mode-host-sha256 = "a929daa9f6a0bddc00c0c9e6402df117b125acd96f9d554f6c99c32c7e66c608";
      };
    };
    "0.157.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "0f1522362bf8c8bbb58bf2fa8a3c600a0b723f1d4e3405ab831afeda32438909";
        code-mode-host-sha256 = "a5b33ff6c7a50134d0885fbbf194caf1ce2745bc57946445cb664165b06d2357";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "bbf8cc81f88df38a33df31b11362ffe03e56af1ba78963073ecc82225098cb73";
        code-mode-host-sha256 = "8c9bded8ea97c0e56b91279632d4c27a04d6734d5663f66e006d24b260c12755";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "e6fbe2798e941b833f7e3bc34010f7443240ac4a149ce1876f32cbfa0ba7d25f";
        code-mode-host-sha256 = "3b31358135e16bf8090efcb0404c44807c512a4fd82387de03a52a51ed05c910";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "db3fe3adaa35c50edfb68a988a117782fe3492960fb63d7003eb6748ccc0657b";
        code-mode-host-sha256 = "47d32419e895c9cddbb664a2890bfb250ef0e3fded3da70e5f2bc61479f1989c";
      };
    };
    "0.157.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "3c45b162b7a76f51325015b1d0a8112c73219b7a9b59cd5762c37c9ba55894fa";
        code-mode-host-sha256 = "288332d2c970df5c61c8fbdfeac64a8bf72fb1ac1945942da4537ecf63138314";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "281a9b806b5f62b70d1e2b65101bda369095f2f72fa1231b8e0410f7901c9a20";
        code-mode-host-sha256 = "3fe5a8fc6b38ffbb40575f1749f89479eb2c344f6d53337b9ea85470605b0c96";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "4c6b1c17c1c5fd0d4fb2951b7481867b95ea732b1feab269c98588b15db16253";
        code-mode-host-sha256 = "e83742806da98e9a77ad24309ebd1629e8227755a341ad0b428f885c97bb318e";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "e98c1e8e028e8137fa2d2415c82ec58e7b3701a627e3554aace5b3ca31454af2";
        code-mode-host-sha256 = "3516f9b8bbe6bc06ee7bdb92b293a17eab194b3f10b9b9ea10c5b839e972d7fc";
      };
    };
    "0.158.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "341c4a08f9ce1935b3007376dc2a3d50a0a89112930e9a474ae61367218f6e8a";
        code-mode-host-sha256 = "19363918da75f5d2b805b6fffafd84ea3c8976e03e751192c04aea5bd70d4ab4";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "bb3983d45f53cae150c7798993748be75cdd9774c60d1f284c09dd28a919e069";
        code-mode-host-sha256 = "b4a7ecd9808f0bcb673f3fb70261528c646fdb0aee1f89798550ca8f7ea31b48";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "91e3fafe5ff845a8f685a05d04919146fb30fdc9245af1a42a2f7f239959e90c";
        code-mode-host-sha256 = "541bebec84765ad0d21a3591bed18e251dc1cf164cef203e05002fb045ab1cec";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "af9f5aa6e6662accf9d707cef0d9ca083880a173a9c2b6c22947edb7830e5778";
        code-mode-host-sha256 = "5455c64be4ba371444710895aff6d74d653985a3bfc454a8b7fe42d6e6d11e3d";
      };
    };
    "0.159.0" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "976ffe03c2d064ebeb5a900f523c4d4a369f299b5193e2232cfc05a642739d33";
        code-mode-host-sha256 = "40b55636ff9dd1fa010143e11351c6d356feb3f8cacdabde592282f2268be10a";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "6c71ac93a87196f80303c3e23a8ac559a92a2f30dd89e7f6848074aab615b7fe";
        code-mode-host-sha256 = "4a631c18a94c3525778035b97e5c6ea286854e9d835d90a84be651023abf8d00";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "16a4e75d80e7628fa23daa3d949442fbcff955875519d7d5788f341ee85fc16d";
        code-mode-host-sha256 = "4b09c8acbd38edb5080ef8baf7a429fcbb95db6b39f66dcc8fc37afed86c4eb6";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "6e587a08cb39599816c598b07e17b4bcbf9d41b5c1c0793a4b632b6741e9cbc0";
        code-mode-host-sha256 = "f9d22969e793d7320f9ca0c2c0e0d0ec65400ac755ce20b809b64369985be947";
      };
    };
    "0.159.1" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "5098086ea2fda26bbe63b164cad03541b4d69e4177962bc475daaf008512945f";
        code-mode-host-sha256 = "574e792ca61377cb8356c7afbc88245910a91daff5159029e761d7eb37c9ef75";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "041a489866e18e42b444c712b60098bdb60fe53b958376af30b24973fa5c05b8";
        code-mode-host-sha256 = "ad414315a4eba174260abc28c8e3b9bc823470238b0be41afb605b4af3beabf7";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "84e7be7c58ef9b6e1609d9c5f14a8e92506fbf276dc35c76a8f121e83620af95";
        code-mode-host-sha256 = "aa96b7ecdc69e6889e9a74565f5344b68783c83da4fcc3dc9daaac28fd8e9b08";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "47af8bb41b00eaf3a809c27d5f8357740910373a6a5dedb54f9ee748cedd6851";
        code-mode-host-sha256 = "3b8644bdb39dbeed1ab55293672dd0fce1f3b8fbdd9175308d7468b4af0d54bc";
      };
    };
    "0.159.2" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "025deffd84cbc99d88ef952e585dc67c7c94e4273f89ba3d45f7e5799743c13c";
        code-mode-host-sha256 = "4f9f3c0e3eabe9bee128946bb04cc9523423e82f9751880b7f03d41aa9e482f2";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "3f4e1f71aa05b1dd3d02dd66e780f7857cf19c693498a171f038f74ef3ef3be9";
        code-mode-host-sha256 = "cfe7d17004ecaaa7c7b9084d89746bc99e815ee4b39a1b5d686b430b6b067cc1";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "472ee4d49464a4f8792bbf0162bd9ac18d7036dbc00900a03e95f715887e930f";
        code-mode-host-sha256 = "011967737e5eef730963dd63636e1006408ced43cbb3d6ca68c5c233998d6430";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "26586b0d246d41a799b0ef8ee1add370f0fb0721b3709340f28db612381616ea";
        code-mode-host-sha256 = "fb6b0c4a7b24ed0728d1208ebc0061383da60debc6d61cf63e02c48ac7f7630f";
      };
    };
    "0.159.3" = {
      "darwin-arm64" = {
        target = "aarch64-apple-darwin";
        sha256 = "51de50a39ea592b5b0a64ae0474548c282181cb6b96d9bd08965a682ae12774c";
        code-mode-host-sha256 = "d1a3254374b733fff1fa31cbeb20f65e3ef871e3431c196353dea189df15d4c5";
      };
      "darwin-x64" = {
        target = "x86_64-apple-darwin";
        sha256 = "cbaea8206d3189b8a7cd7c1b476e14a541ab22d469c37253f758ff71d4ed24b7";
        code-mode-host-sha256 = "d27385b2c5bc0cd9537154c84abafeeddba38f93e135257f1cf6ca4e862fcb9f";
      };
      "linux-arm64" = {
        target = "aarch64-unknown-linux-musl";
        sha256 = "cd5f307b3fcd6080773e684b86c3114a67d4f1c61dc447be09876b552eb4bea7";
        code-mode-host-sha256 = "7cbb47c472c2dc115abfeebf52ff11bf66eb364bf8f5d14659742615919b8e6f";
      };
      "linux-x64" = {
        target = "x86_64-unknown-linux-musl";
        sha256 = "b48ca1b2d6b1bf42b944e02c3d937c898e24651916684cdc35fdedf31b291bcb";
        code-mode-host-sha256 = "0f58dd9848c717382e5223e39c1fc8f43a8f4a8cbe20d7af0c0dee0ef3abd438";
      };
    };
  };

  # ─────────────────────────────────────────────────────────────────────
  # Additional third-party agents (rolling multi-version). npm agents are
  # FULLY populated (platform-independent JS; SRI integrity is authoritative).
  # github agents (goose, opencode) carry a REPRESENTATIVE slice here; full
  # last-2-months population is a bulk-download CI job (M8). opencode's
  # linux-x64 asset is the AVX2-free -baseline variant (older-CPU server).
  # ─────────────────────────────────────────────────────────────────────

  gemini-default = "0.59.0";
  gemini = [
    "0.54.0"
    "0.54.4"
    "0.55.1"
    "0.56.0"
    "0.57.0"
    "0.58.0"
    "0.59.0"
    "0.60.0"
    "0.61.0"
    "0.62.0"
  ];
  gemini-npm = {
    "0.54.0" =
      "sha512-Olber5MK116YhYzdSn0/UPNo3rbxj4CJEgSBARIELwKFm1NHGJ4Fc7kMjvEPPLtxip0Aki8xUM28HG4sQ2GE0g==";
    "0.54.4" =
      "sha512-m8PojLyuV2U6/CinUYHVBWHIKaADwIIS75ixcl38PbX8+ancyEAbS2EzM8Wy2U1kT6kfdtD4YR6U8s1//xFszw==";
    "0.55.1" =
      "sha512-leEv91V7J3YWhZdXqYIj4nTl0hXl8oNos5aVR0whPCFqVbRvoFPTzaQOHdI2UIT1wGgp+XdCi4qUrFDnUFN7RQ==";
    "0.56.0" =
      "sha512-q4oBfb/Oh/HNLMYBOJMp88/QQ8hLffnB0ykoVThi6A5isbGHJ/ylWLMosMGqukKY0Q1Jv/XRDpb46Q1BV+zQqw==";
    "0.57.0" =
      "sha512-I0V03d3k0J0ZN2m9u54XhN3VcMG+VjyPzoy7E9QV8lhzd39C6UgaZGLZNsOgODOtDhK8YMijHJWJn+Qxop2umw==";
    "0.58.0" =
      "sha512-++LtUYMcLE8dVxMcuwv6kIp8+h6z+std/7iVE+vSunkrwNDaWMFkWw/psv2RSySWjr2A1SsEEIGCK0xULWY2sA==";
    "0.59.0" =
      "sha512-RHcjpQEMwVkrWz75mEFsuMuM0JRVJgzLQzkGhEY6SE0KjwOWFA1wYKTUqpzDUHprcE2mgcTActyd4ihVdC2dpg==";
    "0.60.0" =
      "sha512-bp6aLytN+beto8sTHIzMyK5Y6Ry5mMZrBdNGx3EiAjqIpS99B8c/Elha6xyYRIabgFs0Q75/xDauNRAqHGY34w==";
    "0.61.0" =
      "sha512-dbQ9A0qBtFJNi6XBkHvfZ6Azpn6PNgH/P8h2MZ67RLlX8hSAVjup39CRWqdRxZv7YXIuhrFaytr8y0jKnkoxnQ==";
    "0.62.0" =
      "sha512-A1rw0Tf2sHLpGncfYdaq5WaJIufKAP8il4BmHD5Yw4ewmB/Wo0vRQb2bEvx7OqyaPFPZCh0hVhcMKsICZyIBww==";
  };

  qwen-default = "0.23.4";
  qwen = [
    "0.21.4"
    "0.21.5"
    "0.21.6"
    "0.21.7"
    "0.21.8"
    "0.21.9"
    "0.21.10"
    "0.21.11"
    "0.21.12"
    "0.21.13"
    "0.21.14"
    "0.21.15"
    "0.22.0"
    "0.22.1"
    "0.22.2"
    "0.22.3"
    "0.23.0"
    "0.23.1"
    "0.23.2"
    "0.23.3"
    "0.23.4"
    "0.24.0"
    "0.24.1"
    "0.24.2"
    "0.24.3"
    "0.24.4"
    "0.24.5"
    "0.24.6"
    "0.24.7"
  ];
  qwen-npm = {
    "0.15.11" =
      "sha512-jWQRLlIYEbLuXBlxhXiwUqVo7Pigtf6EfKsUacqT0eoGx/WktNuLSituorTZTRGYcutVuEsakYZpnPeyc1aK8g==";
    "0.21.4" =
      "sha512-vZ5jOOVG9Yev0oKxBEscyntgZofHuVqXbBraWFds3bV/Ru1dpQGmwNFJP0fevoR5TLOWNbiOv2DPLz3vhNd0yQ==";
    "0.21.5" =
      "sha512-m3cKT8i+bcEjtzWWImgv4oReMSMuxPecvoKGkg5ciS4xlKGuJOHNAROA68Di5mSwMOorACqTjb8jJVaQusudhg==";
    "0.21.6" =
      "sha512-sA5dcdH03ilVH5Ze/oREJHuUlYF9b2fn2rucWWqnvC5Q7i/t9iY0rSRe32UXZquPFuo9V2DVDodEOUFqChz9kA==";
    "0.21.7" =
      "sha512-W2x8NmgMlPpMrZ1odRgEDiHH/bckrXtryCz1KnttwseDMpOLVTaM8Puo1UW5dxNv5davdhURupb6uVdqKVI7og==";
    "0.21.8" =
      "sha512-MTFLjVPVFgX/eNGP/SYHYqbWxeoQezPJ4PHLdGOFnh2UDfaDt3JzCyUZNL4iy+ZFM0I0z39nI1S00GT+IojFQA==";
    "0.21.9" =
      "sha512-Lg1l8WD5q8yBhsoYrGwgJyhX77EAxd8YAzEizvG8WRPrzXeBfAyZOgkLLLT5OUTWtZYEHWAIKcGVdH+r7BiXxQ==";
    "0.21.10" =
      "sha512-P8bInQe+48ukfc5hq/PVS6rCWkEXyfDRoWfZ+i1i39Dm+6zme7BOkD7YiObeaWby+ILzN2GJTaCQ8ORNwpjatg==";
    "0.21.11" =
      "sha512-0UIAcIw3zXdh0BUJZBClUkiJ7JkMte0Mfe1mIA3ZVQ3KrGp6R2VGioYoSD3przcTduCivdp7Sk06Geeh8K/kKw==";
    "0.21.12" =
      "sha512-jN1OahOckJkrc8mnT/uqLbarYLKLmlc8gttmcHOg2WXYItu7S0sBzP+0dwBUoi/zBvywu5Sq1ilj6Eh/k0r07Q==";
    "0.21.13" =
      "sha512-xXyOK166EEeTjHUh9BEdH4h7Afhz53k+jJAv5mgFxQYJbHf25oxif6WRk6jvYGwMxpEdL3vaoURP/QQiplN9lQ==";
    "0.21.14" =
      "sha512-+sheZkLj6K34SKN5r6lZ0yQBmJrLNWyzflUmG5UNk3Ycdha643Dr1T3tv5PI3HANNoUiBVMEjTqQzU0hHCe5kw==";
    "0.21.15" =
      "sha512-f4ER/SRVLpwhcqzuytK3Qeq8bG9HnVhv7f7wsf3cpE/AkRfzKSvaeURnW7s7zI3nWkEqA7DM6njSLYS2s6DWDg==";
    "0.22.0" =
      "sha512-y66e3+gVso86miKbp1vc81cJ/RGx/OKvVlFGpMX09tFS3jvQyEmqa4VPYAMx/++04glRGIYMyv98pipoMMN1Qg==";
    "0.22.1" =
      "sha512-sDki8GaxUA7eEbo1SQNd15TXiP22CMmOpUmfKeDvl+vmyw5sMwX5XJunQ8R4zReRV8z+HIaqqK5u28UX807lhw==";
    "0.22.2" =
      "sha512-u1qzaUVDIn9GTEroUtOy5mVaGYo3eGh0P4A840Aac8PkZu9ob4wMnQFgTVVD7rtjj9BY6WLFuMqX3uP/zXw9Uw==";
    "0.22.3" =
      "sha512-8Ngy/ZEn+idOyN3k52K9TNu/XSkNfS2hyzsikeSDe79kRd2/eMYbWLOZq6LHSGVYXVNpY6ktpfZLthxY5AHWeA==";
    "0.23.0" =
      "sha512-foznQtmptzM7DtYGPALZVtwUBVTsANYc6ytWOfGisXB7FgpzNmYT6xIHzh+26RJD9Kl+qzRW0gFp/AkqRouhnQ==";
    "0.23.1" =
      "sha512-HEAMzo5dbHA5N6tzAMgm+oHlfN9nZ9yO9GTQF1usayoVVnUO7usyDGB5vnMFVMFQB5jgb+ztLkclB52JUy2KLg==";
    "0.23.2" =
      "sha512-OthkaYnzRauVopk9yhgbQUfbsQo/B45fB76yHo863gRiv2cp8NmDOs1+79KxPb0zoi/G3fC6OvUHVgqdCCcFJQ==";
    "0.23.3" =
      "sha512-QaBNg5y/nfKJCMdVYjZmEx9n0StGTvg3NIYRExHIy9OWgBQ4wE7MQc7YrAMvy13pUmqJhYlpwOtvNsGDAgvYdA==";
    "0.23.4" =
      "sha512-qrM7Lwp9S6LfIx8Mh9sAr4aBPyUa9W0k72uOQJPsJ6Z8ClAzoEQzkdLD1TrchioJicgSckM1PLyendibyXHElA==";
    "0.24.0" =
      "sha512-2NJiNkUcbPm30UH/iMBkRYVZ4R8cKH2qpJPIEOSIajhPK1mqVGngDymvYwm9VCZbN/g9iZ11RihAdHFWfePqRA==";
    "0.24.1" =
      "sha512-I69Rt43Q7LFrOdbHHMVfrO3l/f8E6Qdskb/ja2LX5nVone69ioQsggrIH9nTERkUjWoJEvdOlbjf33sbhuBfxA==";
    "0.24.2" =
      "sha512-Dx9A8SVIPcT7P9R3hyoBy7aWn1askUssB60OO0E0MCKAcbrPqrGStHB5lgHoLFREfAopRzjNiYUIUr5MNEQZlA==";
    "0.24.3" =
      "sha512-DAwXSdLFNmP2udO0TXxpj1U16EJKOmxc4OBrZvlgvzMQLwbG7c403UjZVLpHldISnQxX7bbFtltWuBr+FGXCiw==";
    "0.24.4" =
      "sha512-pmexy/Nj+BKd3Un1ogqGQE8V4GJn5B6N9PQOrU1GH+lMR29kn6Bgf6YdbZa8hNIoTmAKT1LTPK+P8TibZRPPVg==";
    "0.24.5" =
      "sha512-m1YqzSqwXLUFXvLLwnH8qAewEtMCV+gjYVWZbvvGaEZivFXhiXMBsh3C/hlZ7EGgj0BjVKS4i0PE3KwPYGIsLw==";
    "0.24.6" =
      "sha512-bifj+Nw4xOn72RHKuNRt2avZxHFkIxt/Qaa/Rs2AERNJ53Yh6BRAXCidw89hTITaL0CHNl1aMvG9ZT+mT9PBzw==";
    "0.24.7" =
      "sha512-NE+Ps9juMJS7DaHEVENIAJWCrzTiO/2bNq2TidmxmFc0ZbSMVKCfX3tlu2RY+CoP8xHFfUcy3MfQDQNszBJpJQ==";
  };

  copilot-default = "1.0.83";
  copilot = [
    "1.0.78"
    "1.0.79"
    "1.0.80"
    "1.0.81"
    "1.0.82"
    "1.0.83"
    "1.0.84"
    "1.0.85"
    "1.0.86"
    "1.0.87"
    "1.0.88"
    "1.0.89"
    "1.0.90"
  ];

  # Amp (Sourcegraph) — a continuous-deployment npm agent tracked with a
  # CADENCE-CAPPED rolling window: within the trailing 60 days keep AT MOST ONE
  # build per calendar day (the latest published that day, by the npm packument
  # `time` map) PLUS dist-tags.latest. See AMP_WINDOW_CADENCE in
  # scripts/agent_versions_common.py. Each version's per-platform native binary
  # comes from @ampcode/cli-<os>-<arch> (the same "npm-platform" shape copilot
  # uses; SRI integrity in amp-sources below).
  #
  # CAVEAT (mirrors grok's forward-capture caveat): this committed slice is the
  # most-recent latest-per-day run rather than the full 60-day set, because each
  # tracked version needs a recorded agent-requests/amp/<ver> archive (coverage
  # gate) and a per-version nix build. The add-only discovery
  # (scripts/discover-agent-versions.py `amp_diff`) grows this slice toward the
  # full cadence set one day at a time as archives are captured.
  amp-default = "0.0.1790820109-g3273db";
  # The first entry is the SUPPORTED PROTOCOL PIN, and it is here deliberately
  # rather than as a product of the cadence window.
  #
  # amp does its inference SERVER-SIDE, so nothing mocks a provider request for
  # it: `crates/amp-poc-backend/src/amp_proto.rs` stands in for Amp's own
  # thread-actor service, and that protocol is reconstructed first-hand from a
  # specific build (`crates/amp-poc-backend/SPEC.md`). It is not a stable
  # interface — 0.0.1786910444-gbc03aa aborts a run with "Thread not found or
  # you don't have access." where this build creates the thread and completes
  # the turn — so the Windows DIY dev env installs exactly this build
  # (`DIY_AMP_VERSION`) and the loop-mode matrix drives it.
  #
  # It is IN the window because the two sources of truth must agree: the
  # `check-agent-archive-coverage` gate requires every DIY-installed version to
  # be a window member, and the window's earliest member to carry its own
  # archive — which this one does
  # (`agent-requests/amp/0.0.1782120930-g64087b/tools.json`, the baseline
  # anchor every later change point resolves back to). If the cadence prune ever
  # drops it, the gate fails LOUDLY, and that failure is the correct signal:
  # the pin has aged out and `amp_proto.rs` needs re-deriving against a build
  # still in the window.
  amp = [
    "0.0.1785701947-g840756"
    "0.0.1785775571-g90a48e"
    "0.0.1785875347-gbc402f"
    "0.0.1785961745-gfab117"
    "0.0.1786054439-gd42f19"
    "0.0.1786133514-gc956d5"
    "0.0.1786219538-g8a5763"
    "0.0.1786305972-ge46792"
    "0.0.1786403920-g1583b9"
    "0.0.1786479162-g7d4a99"
    "0.0.1786565549-g82d377"
    "0.0.1786662625-ge56cab"
    "0.0.1786738049-g32e30e"
    "0.0.1786824065-g013933"
    "0.0.1786910444-gbc03aa"
    "0.0.1787001563-gacc318"
    "0.0.1787083307-g3b8169"
    "0.0.1787175608-g1d824d"
    "0.0.1787256233-gf9b5cc"
    "0.0.1787342526-gc11bfb"
    "0.0.1787428878-gebb20a"
    "0.0.1787515258-g1cbe6b"
    "0.0.1787601851-gbc9885"
    "0.0.1787686574-g5b2873"
    "0.0.1787776913-gb1a751"
    "0.0.1787871856-g1d9c4e"
    "0.0.1787947269-g83b159"
    "0.0.1788033637-g4c86ff"
    "0.0.1788120033-g8918b7"
    "0.0.1788214426-g044455"
    "0.0.1788279758-ge2ac2e"
    "0.0.1788367255-g70055c"
    "0.0.1788465626-g21374e"
    "0.0.1788555400-g0eae53"
    "0.0.1788638425-g646a48"
    "0.0.1788724845-g756d1c"
    "0.0.1788811227-gce258b"
    "0.0.1788903327-g45e79f"
    "0.0.1788984043-g8be0db"
    "0.0.1789070426-g45e5fe"
    "0.0.1789156837-g39de4c"
    "0.0.1789253948-gda72aa"
    "0.0.1789329654-g2cdf19"
    "0.0.1789416054-g834320"
    "0.0.1789514932-g161c83"
    "0.0.1789588847-gf375db"
    "0.0.1789675234-g2899fe"
    "0.0.1789764455-g07cced"
    "0.0.1789848041-gfc88c5"
    "0.0.1789947666-g0115d6"
    "0.0.1790029976-g3fff2f"
    "0.0.1790113007-gc0c797"
    "0.0.1790179256-g22a153"
    "0.0.1790280054-g69c3da"
    "0.0.1790366488-gdd50cc"
    "0.0.1790452833-gea4e33"
    "0.0.1790539243-gec0608"
    "0.0.1790625640-gdbe3f3"
    "0.0.1790718776-g48e450"
    "0.0.1790798464-g1c0876"
    "0.0.1790820109-g3273db"
  ];

  goose-default = "1.50.1";
  goose = [
    "1.46.0"
    "1.47.0"
    "1.48.0"
    "1.49.0"
    "1.50.0"
    "1.50.1"
    "1.51.0"
    "1.52.0"
  ];
  goose-sources = {
    "1.46.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "690534819f2fe8242171eec1685144f2f55f6897568c149a226bc07c3b2f527c";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "0e7e9c62d3b33aac76bf3ac845251d995d6681dd64999ecbed4aa0be097019b3";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "e8c071ef75c1d8d036b3c4a791fb2be9e700f61a43e686c581e027b93e97dccf";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "23f0f37717406cc13bb55232f68932e152eec596643d26a92f9b21410bce4331";
      };
    };
    "1.47.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "f3d6393ab88b96f037214a12c642cebf046cc56c09107ffdacb37cf897976722";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "03a9bdbdc361a023166d3eff4af701816fdfefb66190ebf976eba8d85b0f8031";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "d51c19d0eb7d97c1916d39a5ae01af2cf8a27665165b5082190ab76de64914d1";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "446e014bd0412fcedbeb2dee845d6d5bfcad630944b01280fb35f6e4feb1112a";
      };
    };
    "1.48.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "d502945fca78d8e58c8f56932973f454ad57d0754b272f5d44f696a4722da49a";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "17405c94bf07ccb8c2f5414ebb045dc409a2d54fa1b9127c8137a2add617213b";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "b6506e73ec15637ac7cd8d3c09df97f5eeff5400946a9e8f0d4c8f5905e53f3b";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "3c38c790723fde4532357f35346b7190bd70d198e6be559f9ffeac4cf7c98152";
      };
    };
    "1.49.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "02549bf884f9002411a720c3648753633382a014b72199a61bdbc1ffa21fad57";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "88fa95b2f797a4513359f26f82fc48a3b1320857be26aaf8a96d6e518e845a5a";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "833be4a86ed47e39e19f96e3fce01ee6170599c6e1220248c4e38187d245d3cc";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "38d5035e4a786f6b62abe0cd0f2bef7e6ac8041e3e006e2000561dd8df6aead3";
      };
    };
    "1.50.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "6f1f1fb56868996af2652e8b5334d29f970e56836e200c4ff57e92de2496fccb";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "4bfb0238d8ec54343f683ef28506d609e5889861f0fd2f6a3c91fb8b02aa7dd7";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "febd71a6a25c3aff7dbcf566f78d2864e87d886c33c4ef1fee2f67fedd334063";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "6389eea4440178de006fa148d466ac411021315ff7f72b1014beae2d445851e2";
      };
    };
    "1.50.1" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "38c12865c13c4f820f92cf6f8b98b60d0d44a030c7e1d78a45ad817488b39d16";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "7cd653f5ad2f610489d94de6cd1557479cbbce4ca08e60c4d24ad0cdd9ce9bb7";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "b6ac038c2220fee7b56602fa63f9d7a3d6caf9de8d935e8ded435be12483ae5e";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "2c21e82360f3670f52decb6dddd91857aa6c181cc30e4fddb699b3bf96189e2d";
      };
    };
    "1.51.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "07699b8f00e1275219253b698c87cb1c2a28ab154e708098d60a383cf9e925df";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "7bb8e670059dfd8b2dc99076d128663be93f2de9e57141a62b2213c64899442d";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "e47da01a5378383b050bd736be3989d94ba8160d0a7e7df8280ddb2aec6fd306";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "fc53761f5b907499d5fe21ef940c2bc57b2d93b4c8b858be24261cc136c6108e";
      };
    };
    "1.52.0" = {
      "darwin-arm64" = {
        asset = "goose-aarch64-apple-darwin.tar.gz";
        sha256 = "7674b0124aab685c71f8782fb7e65bac100c736ce3de0c9d3bf46ba07910e412";
      };
      "darwin-x64" = {
        asset = "goose-x86_64-apple-darwin.tar.gz";
        sha256 = "9fb8f60f36b2b2545f5e163a68c54b83c62e5c8baae4914d7aea377623a44cf9";
      };
      "linux-arm64" = {
        asset = "goose-aarch64-unknown-linux-gnu.tar.gz";
        sha256 = "ae602c4f6e9a785bf087da52c89908d4dc6aa605dcc17bf83293873f626d9c85";
      };
      "linux-x64" = {
        asset = "goose-x86_64-unknown-linux-gnu.tar.gz";
        sha256 = "4aee1f770b405c44194c0e9407df1fb06bda4c50eee935f0d8fd10731821cc5e";
      };
    };
  };

  opencode-default = "1.18.31";
  opencode = [
    "1.18.12"
    "1.18.13"
    "1.18.14"
    "1.18.15"
    "1.18.16"
    "1.18.17"
    "1.18.18"
    "1.18.19"
    "1.18.20"
    "1.18.21"
    "1.18.22"
    "1.18.23"
    "1.18.24"
    "1.18.25"
    "1.18.26"
    "1.18.27"
    "1.18.28"
    "1.18.29"
    "1.18.30"
    "1.18.31"
    "1.18.32"
    "1.18.33"
    "1.18.34"
  ];
  opencode-sources = {
    "1.14.49" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "a92adfd5ebd859a3f9a05435087adff4d658e12d09f08156327de7828357d46e";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "600da2792b8b97157742193266e9dd29ea7af11b1d134721578b75d0298d3f14";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "b7e6cbdf27c030c72846319c5213f8e6af94efa831ecd9edd2f3223b87adeae7";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "c42bf353c2e95b879a5cad29a303eaf24e44d9135af9b8c95e1f925075787a48";
      };
    };
    "1.14.50" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "a5c6d9440d45e18ac7d9c7162b83709d82ec1b2c28e677d3107c1bea369f72cf";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "b999cd3439f4b4b747ac2ee1decf6c6c7221471f695109b368165284b32f3ed3";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "60ef777dcbf8b1080d10e615ff0544da975cd72b906d00f5ee7578bdb3cd38d4";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "f4cf8a86dd787884af7eeb53497e4d48d7772579ab2c6e10bcce8062e992eadb";
      };
    };
    "1.18.12" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "aa19412dd20fc49416742440077fab60944096650072b0ce08e87a16183978e1";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "7aef6a818713b79b7d57d4934b9227a4d81f7887f6db49214fb0416aef0364ff";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "82b9c5157b7ae10acb5feacedb07c90a9b6dce94efb3b7060c863b073a622ad0";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "b878fab8c0b0830f3fae1d1a3919bc0cc7b5eb32271a124dc1d10a03deb6178b";
      };
    };
    "1.18.13" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "6a85ae6de1aeb8e39ae4d977337b03f49168c2a827ee37b6f82c39471d711c63";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "5a119461c6ba265a9406bad616e2f845ee66ab8d004be5b5336547af3415c3fe";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "dd4ac8c2167a8338caf296b002c955141d52a2e9c95ee0a95f4ae9939c293ab0";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "d4471cc260d246b9b2df237ac03fafa75b6723306a6bc306e54dce6e9aa824db";
      };
    };
    "1.18.14" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "ad8125bb649086eb9210a87bbd27ac453a526e2432aebd4d3c9853e2d42e3291";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "78b2e99a9094ce7a4fb38416990d2b9b23e5f99a9992a37b04fb861f24c48925";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "27ede7aa2080002459d8c970a40016bbef49cd13bb467302777da67467f1602d";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "b267501c7a7cb06cd759106fd97117faa09842404d3dbf05c23d48ffe5af214b";
      };
    };
    "1.18.15" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "bd60b57cb9fe0494a5352c807424d36d6d7853cf6dbddb97065c7ccd3c5d391c";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "e97e8185e7b7942f6e14f51b8727dbe023b54772e075bc16fead813680455d17";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "500611819ff88916b185649990505a9be76ad13ca5bb4b9323e5abdd39b1c6fb";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "caab046d311f29d80085979b168995f32cd052ffb7bcffe067b14cd9679d2e38";
      };
    };
    "1.18.16" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "1e670c94341a374824dc6700b6f38b2cb6634baf3ca20e645084c33ce6639320";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "4cfa1d11e665ffb83b68dbefc4cadee0559d008e7ab40c92d14fc371c8b13595";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "4fdce5f9bc877d977304d71c0c90ad6e83efa381fe0edf0a61e6142a625e1c41";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "b075251f373b45fa01cc41b7b1fd6eb2b61c9544383e3399a5e7f1447d1fb95f";
      };
    };
    "1.18.17" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "16c89a8090f8567b10356c4672b56d44f69271d859c15cd04373796292161ac0";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "c80f62a60ff3e1408fb5456772b493c07bc72ca89cb012701da744173c5a2ac1";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "7531c1a110546aaf04b465d98a3bf54018e1740f769077c2526fec6add5fc230";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "15a58070fcc60683218bd0fcab1ae8a5ff9b2c2dc006266fadab64dcca73ac00";
      };
    };
    "1.18.18" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "7d668bf26496fec8686d4e51ebb1ac2bd2e393f0c1620aa696c4c242a9e5806a";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "9581bd7683a7528456179fb11e3377d9ef568e10a935611a2c6722e349454d83";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "dcb1b5ec5687b43f87749560021f9203f3809e0ce5ae44ff9be8ae17083fe4ba";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "05914655854c1dab48f0d52a8af8f74967e4e26daf87dfe6534f57e799a853d7";
      };
    };
    "1.18.19" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "0026326bd77a3277ab3726be237410b19389f7829e8bb3c82dfaf9044162067c";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "ee495d7c30263c2cecb81a4558a9c4d29ac7b27c1df822e9d344a69cb56a75c3";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "506f98a1f618551f1f6fc5dcf591f824bef9d6819d40b27928ad7febcb7c363b";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "0acea3a0e22d4b6bcf7068580def4e151e413a7a4c3f03eba638568b3fababa5";
      };
    };
    "1.18.20" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "b483e547c029b4f0ba381f0d0c5b420bec48c24c2bbec1fb7f22252bae83da46";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "abff81c995a137273526044b528ae0dc66b1aafdebd47198a875e7700a571340";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "4c85612e92e8bca95628cadf7dcd92d4150105954004758b2910f868d97ba741";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "354744f2e494b412e5d45707ede254bb99f11260f844dc26096fbed5df032f7c";
      };
    };
    "1.18.21" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "72f4b6029af185eb030995cfa062d038914e3142c9aa38f714fe56448e6e87d2";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "405559e5873a9131ff6bcafc413f46d4f199b4401f232d00bcd301d97ea7cdfc";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "d30d2cba74617f4e7b96e25563c9572ffe453f9eae70fc0df16286813537ee72";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "64acfb7f2857e7b9cd2cedbcd605f5a9ebf3bc3d786b0ed66a560670629513da";
      };
    };
    "1.18.22" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "79ce381136a0981953ccc329417678498b25b8d32c2a1a7b55ee5ed25590f94c";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "d1af85e1e63a0421f67d3e70c61c7b56393c7c32ff5ef4e49f02f3b1f29c3770";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "7243e7a417d190efa1b7b0981dbf0d6c8aa78ba2fb0181ea23336fdbb51c5178";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "122d05c267497e1802a6b65e61318e288653b08730b79b96814e5adb626849a7";
      };
    };
    "1.18.23" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "373cf36673836f2ce8847295a0bb2cd2447d03c769b44d84185916bd471b4274";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "6b617da75b5773836fcdc7247d7ea2bd39aec942a58b89a041bafb3d4d2a8c23";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "86d3afaf4e8784f9adab189be2a315c12b27ec40a04b70defbe70595c3cc7c65";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "5f375b83a33ac67af12e0767baa3b987c8b9034c8f400f4a2e245c1cf371e897";
      };
    };
    "1.18.24" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "5d5dde8368239744756605a8bfa9f4609640cb0e5db29449fad9a9ecfd4dcf22";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "489ea31011ba89cc328e6b7d816b18f7aacaab0ad2f1f649113a5c13c722153e";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "36da48300e502a562ff0d1f2621f9225a5c547955f0fddb411ec8585594b1d1c";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "3489468b965e2dc2a62597b0c2b29949c67ce701be20fff9e309f4005b813870";
      };
    };
    "1.18.25" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "606b09722d98069605e16037fb8c3c7c8ebbfed9ba713079a5efb2e5b065ae27";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "6c5c569f779b197e1df6390c62278bbdf0e73e7cc248a429648680c63a6f3f1c";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "35ef77897425e41b5183a2c21ac4fb1d4d944d82a94e3c920f57b5490af11ac5";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "ccd10586611b598b1eaed7c05cfbcbc68e3ec09e736b360da09b1d615d922968";
      };
    };
    "1.18.26" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "b05d383149a5a417140e8edebd83064142fa36e74fdfcd5f791919dcb12fd33a";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "dc1c641bc391f28370c30e5ca95d51b0bb355ab5deb387f2d2adc3d5ad56c68b";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "90b99cc2356fea188d67352418ad7223559841178142f719848ca2c88a689c3e";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "0b618fe94b457ff5b27d0f918177ab78e1c096f54ffc93653e03907e818798bf";
      };
    };
    "1.18.27" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "149b0c6d272d0059b8b5ffcd18c84b24f1d6cbf585942b10e60c601211992eb1";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "e182eab3a6bf095ff773d303bbc7938d3551a636eab00625b599ad6383fabd88";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "8cbc134eb5e100baf61ee7196150f503e352056e703276e2d8637c38bafd2c39";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "79810a59cd0a805eacc897534d5514e28a042a908679d0378447a2051841bd10";
      };
    };
    "1.18.28" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "405bda35587a0d140f2b691ba77b0e22492e34c822ed1de6869adfa344f50f47";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "9e3443c5c57d32a93a4f401e2afa377ff46817053e1050fcbd9d2362816f4cd0";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "ccb0d39467eeccc52cdfe1cccad0114304366cb42073b906d970a487ca5b4497";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "e0a7018b59d8d99845a1d431d9e4a1594d221a1cbde516741b1466d2c85bff66";
      };
    };
    "1.18.29" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "fe764f7f360c584a83e18dd5f23fb1a6b2725f5ee8854b0252fe558f7798e946";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "9858853e7bacdbbd22c2d70c377e009dc4b354dd04f5588705411e7afb89fd2d";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "70baf769395ca4e7a68924026530c390eace194f3b7e4919d4efcb2aa2eed3c0";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "03a3f2f063e23477e3e4c3a738eb389f56c5a6ecf54d6a5a6d91caab557f042d";
      };
    };
    "1.18.30" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "a5e43d6887386efc7d68ce49ae28e3bbdfdee3dfd1d7169b612c3ce67e53b1e8";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "7453007e58ff122401438d95ccb24334874b5908dcaee77883f96c23395d5710";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "4111a55c2a02c0fac314bd51e9a2330280e6d29d2b85b9554fff6d62612566ed";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "60c92147d0d86ca606dda8a77260d3c87e0ef959eb2d8dbffb34df6d8a64e063";
      };
    };
    "1.18.31" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "caf7f31fa1aec2353ea859d4ef9ab824c6273d941b016e88d51193fa3028d34e";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "f8510eaf400f07c3a2014e3a517e3650c705bcd6ac3e6740351b723ee685042f";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "d4e332f46b227448582c0d9fc75f6f826dfe95c9f751bc2011fc4d937a042be6";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "b283e8dbe9e6fc224bb4b79992ce3bd2174b8b7b0c3e7d1b4e6024a1d11edc84";
      };
    };
    "1.18.32" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "fa643f93401c13508d8d513780e54ce9cc01203d501114be9b88d62408b8101f";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "a24bf10499382f8855e19d2a081b8683e4ab99c7c2affb32dc89b17c8a00ccd6";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "568461b7d4d8c19865c97e9a1102e613049c6039d01fe772154de873c1865840";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "763af386ef88a8cab18df00fcf055690e5a55e31a7088beabe02307142a6adce";
      };
    };
    "1.18.33" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "24b12873e605b3db3387cb355f43ba7451cd6065c180d8c188663337d2eeb553";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "90c7e7d9ffa0d8691ca0f15b42a7b89b72e17a4d26074b9ef06559ff87b221ec";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "c63486624621924bf43be5c01abd252885661a734814224f6d70188a33aea858";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "440ca65423e99505cf285f8660684503cc54f6f9e6b64cfcd11bf412369be6d5";
      };
    };
    "1.18.34" = {
      "darwin-arm64" = {
        asset = "opencode-darwin-arm64.zip";
        sha256 = "8522b70f545184b3a8d97c5ca4f814093b2476d72aebfda8c48bcd072ec31d1b";
      };
      "darwin-x64" = {
        asset = "opencode-darwin-x64.zip";
        sha256 = "66bf0638cffad3b65bd6648cc3947619e1dd71f4bfeee0a81e087ac036bb1088";
      };
      "linux-arm64" = {
        asset = "opencode-linux-arm64.tar.gz";
        sha256 = "bbdb3f00c2c51e42e315525233151309724226a8776da8e9145e3b0fa3d5310f";
      };
      "linux-x64" = {
        asset = "opencode-linux-x64-baseline.tar.gz";
        sha256 = "24b0d458d21ef548b2752166303defcf7f4945b049fb4876ab78dfaf86d81b27";
      };
    };
  };

  copilot-sources = {
    "1.0.78" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-P11+VyWg8ad0WlywGtO2d7AxqTLJv4hkUicFg6Ycth5lfk00aCu/74YOOZSPO6C2bBBJhAza7oAdmauM6KEojw==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-stimP3WDFs2GU8nJzTJbtRpZViV4bsf80yg7QrFq+G4RISQ3Nihg/3/H0U6UQF1+txMJ/Ohmb5RFYxSw1Hj2sw==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-K31PRKGTm252V1Lof7ypjg283R2QSm3BgoCvZfX2taos4wqC3SaTozSQKwW3dgrAx7A3G3SGEoilVCNqfigdZA==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-QK3oMtAn9dIv+1u1kx0xNpZNtZxdI+uZVIyLl7myp+Oh2Uj8BLagVv6a7uP0cDphO3TgfIdlvpepCe5MIcx0fw==";
      };
    };
    "1.0.79" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-rsw7JoMvlcxXb0yx08oIeEc0x2hUEwKSfhX9ESKfdMVt0Ckrzm4OEvNUyzOpOnLJ9+l3h/aI+u1w5g2ZU2K7UA==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-D983e2lXYnq+KhjA8mTZXonY1+LGfJN9BM195J73shUvx49nRJmibDHWLvVtGeYc+43evGUOAQrOqOspAhhWPQ==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-qqaNkvi92Wg+4OZk/kTWC2nUG72G0vV6eRAo5+PnKaPmjdX1GsI0a+lPxXPEbzX0zYLi/8yrUyANwyyNEsGgXA==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-wzotZfvHkItutciLFMXZT2k9Qiii4Ta8tsVDCMQ7CP8hPxV91FyJ1yf3+FFSSfPvWrfYM6BOAiqIuX+LjgRuiw==";
      };
    };
    "1.0.80" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-fzn4PnSx3+O/a3ip72KVsjnzORsEygK+0i21bFAnFBYS+0Wi1Pk+o/CmNsJ7aRbf1enSJrcH8UDVkyc9pMGEBg==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-PKsyGk5DccNzR3bYXcYTGB9N6sHzhzGqEwq/2t1qBwqPbrC98Zo2dOT2G40/QYpJ4XdrGmTmdmfPJQ9PJknlIQ==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-8oXwN2luyHEjIoSk8AkATBjXDhRoQtuiUvC93GpfQKFHI+I1eoOVwIsAq5fKP8jNCF2rOrYFIcTjwmRt38kCcQ==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-qv1ytVNwA3IDK7kcQow+fAikD67t42+AQ8X42bK/7oudNiv4frVZMO0yh1DYIebVRcmEhmPvbVPY/ptVUK3cbA==";
      };
    };
    "1.0.81" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-VKHJTwRVaNXOmSkMjuFAotZxWNsNLSz3ZEiB1vpUqOYT3AsGMPrj8MIwh64AGfoLa91n4GyotGVbxwnsW8+K4g==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-O8BHh9d9j86RokqSYhgX3D1mA4t6MZp5OOneL1n3TPR7J+bEq+Catp+UBVGsJdhsuJ1Oasfk/z59Wit9wnc22w==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-GhHDhRkeWM3IfuouVGrU8UuXF26kPlV6aINSZyLIkrjY2AG/rro7NXNPeMKYT07HksoAWiMUrjEel8R/bpPplg==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-qhoiWIqfpvHcajJ8AVKa+ibKjD5k8Nccd9sfAJt5AMYN+Rv/aSCZojmnUazYv5UJAwStaGzep+rmVbTiN+sWUQ==";
      };
    };
    "1.0.82" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-UpVSFA0COmlIakAr7/6WJqJlabtKgY8y5en6La3IxGxXsLlbkGoeevSqyfXvqJyHxaGn0YGpOC1oEPL379JfCw==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-wMKbxK8fpKsbATjn9dE31Pae67H1xu6dmaCuyXpXjXLsNPVjeLFszJZ30MAOwxRWz4dmA8VvEJZmLgJekojo2Q==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-YDQmh0F+GzWORPmNNxQdcjHcXHxcy08dhMhbAhu4cqtMeA2sZWQqhfk9mJhHppMm9U0uR7h0KAB6nsgw/8Bsuw==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-vqmG9665ktgLHAkGKMjp4uVMdHqLxi8uS9zL+g2pMwZUPoM7JxkaSfOoeyYr99caF7J6VIJTWv4LdRNQyG5jrQ==";
      };
    };
    "1.0.83" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-gv+SZRhxlQCmKOlzCCP6B2SOAaAPPc+VYGd6iC9va06wXNlmigYSCBhQeOSQoSeZ0mK2KR7RTM+AbiXLytBUfA==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-f3oQxclEd/HUunTIMTriRIm883ONYPVOETGlEYF6fYWVkllPINMXnlKpM/b6h7fJEjZy8JFDhqqoZ60ezRNuUQ==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-pgVS60eX1mVJ8MFo9SDsalM2X5Eaywq6/rWJg6roHEY4GHNuIx3rHFIdnoQfbcIHcuGYpHuQ/wBbWiSgMKdNEQ==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-G4pe5/4axjULMFpJBU7ran69++7RIn5wlFn8XMhXaFECB18cPVOfU7B9xgoCFbHGFAT4kATl45Fa9dtshKUNmg==";
      };
    };
    "1.0.84" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-rR2S8mcJpWBfuefz7cp2xnsMEjqn69jiNHpQOQNatfUSX/NBfXIPSbTmIw/ni6VDh+3l05Ik0g6ndhsWt6F0xg==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-jXBR51eGvEPfd+8pvHhtjkUB0TRQRjNsvGBtTAumnB2JSrXfUFm2pFa649C3+dv8wGCII8ropZrbAUrxLVRR3Q==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-Hx8Nd9BxqM8RFrflYok5kOjqU9yaqLqeSUbV7AZQXheZzCRoZ8UQ4VOX1M0W4Cytn+JiCjDPMiDY22DbaASkPw==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-uuZtq511ZAQs0YkV6A+715MEyaBfkZO0D194xZY/drmNZcXwckXTqeJI8B1TEeLgyO/wL4LNB4CGlRxkba2kHA==";
      };
    };
    "1.0.85" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-FqoLTSpgJanY1FmuE2636Fxup9sc5w/VnNzvF8OLyXHtlwWzNm21Zl8an9/MOJHEt1442EUxZlgjItdVdeW7Fg==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-nTNJQfP6fZA4HkOneFPlTBtIOnocu9mavlZ7vL+wwgZl+YgVAKnbFwa0OGzSJVZSTr16XtW95rGL/bD88XkJFQ==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-VhiYw/N4mOzGH7AG7h+e2eZ/dlnaS5+BwmnOFOMvzj/fjBCFbzLB8+l/3sHkNh/pmwnqwztGMkm0u2UWmlAxZw==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-2P7bRLwPjZjWY+wI7H2tOZX6Wv6nS3Lc/m2tAWigS9MwH91YpUnJpHUCXSvRW7Q3shFKzFw4KeKL+OOz5pxGRA==";
      };
    };
    "1.0.86" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-OinxattAYZqcVCQPPdlcgMga5a8BgVOXzz9F9qulUOIv+98fWE2mRX7R1s1W+LrqxmHQts6TKROXOBWtcRpdHA==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-YXOsXwDvXa6nQDdw3GRukJ1mOPiw/lCnL4hjxhs7lSlcI6Eep/6qnKHrRtWE+pGjLgrgxGRa5grjpr1oq4HitA==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-HbzCTIsfr7XrX+A+PzdzPrTAahkycizof/7jD66yKlUlSiDK1aOtQSymK8vIViMZfEhSZrY9OUp4atBEmnfk+w==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-ROyWMEP8nKFoa+7l2majzfgA5jaqid0qEYTClf9oooS+8S6CIhKYlW1VO6Lt3lDicoCI1S2RWbR7vJ6ZQy/TFw==";
      };
    };
    "1.0.87" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-g2JDSLjtuMXbv77y09vv+8mbMLaUp7dM71cOdOdyA5POGdAs3EVTY+F4nxqlBtuaSNuQvjK9Jj0oq1rKGHYVaQ==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-WREJu8+JPrCol3TnSdnBVis4nigqcx4PU2okXFrLfUCLIFrPFTK4IORwZ4AilvUio9ZDiMrRizWMTM5E0Ay7oA==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-txu2tOaEw96R8e1cFcn/pJ1Nkt+P5vIrfJkXrVRY8L8tsffk+RDrOJGOotWv8lRgmumVCoHKtoN92BjJYwsXnQ==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-tPpTYbtmtc2Ro4dTxmkRy9GVLJY5vx7fXy6vIKNMY/eDcSi+wxQaY6Hfoy/1AU4lYEcvg5NDAiassclNv03giw==";
      };
    };
    "1.0.88" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-gt52dl+ja+G88RjLuSec59fA8C9HNfdGxKwwqE7eAIJXZYSKwKvuMy4B79WlCtlpnH/QKbs5Z9VsU0BTxe3EAg==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-GO5KwVR5vD1vNRe0jDDXFdpOHpS780ytVSRklk0DT6bK6HIpWXqbfnOasP9OZpPClaAYO4CShkGMhHv6vKRxaA==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-aqtfMpA0B2cdKWydFXnlXawaqNRjG4gC5Dpe+sO/qVXQllSEi8moqiYzkUaVo4W5VEPwIXDLxCbDzsRw7Jt66w==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-wNigl8rqixvtYoRtygNf1NQIXx77MWC6XyqoV7fcfvSwWI3GJCltnczaNLbC611K9Hex39KyiUR5ZmGhQ+LzLw==";
      };
    };
    "1.0.89" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-CaBNRZ1gRgatEdlgL2l/Ykw+79sOOYhBWFh3ohifYL7XgPBLf4xnXf59WlOTRT3Ojm4RSbbu/qVwBAa/elIdPQ==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-C+O/Rx1NuVjTiNHOEfpN2t8GyPhdc8hYuiPScggsXhQz4J2VGXp+l+249HMh/62P8bkZZS/Hze8kJjy03qemTA==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-RQu275/pQFVmuAm+HRMUW0E2b9sIZsZ7jHtxWFRkdG5s5EdfySAxPVLKVpjqw/ZK/w3eWciMqvzJZ0QipJ2bcg==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-wkF+uILxEncP3HI6+ZhK4draB7UVuk043Emx3MGOtdbuS9Ug29w2wKCVdKafIAnc/wj27x32uItBPgv3K5WUug==";
      };
    };
    "1.0.90" = {
      "darwin-arm64" = {
        package = "@github/copilot-darwin-arm64";
        integrity = "sha512-TmNxIy9ANQPnc1clDKCHaCnx9QyEtTsOcf6+rKcNH/gXdyq4xk0UH2MaTCyhGMyXGQWelbo5zf05iJpexE4kHw==";
      };
      "darwin-x64" = {
        package = "@github/copilot-darwin-x64";
        integrity = "sha512-ijhikBWJHQhplFUznNcpdLBlyHBCn0d46iPjZRZGS9wuA4gjhOybChIiC4C5vgbqY7lxx/59+FPmIiETUtXpbg==";
      };
      "linux-arm64" = {
        package = "@github/copilot-linux-arm64";
        integrity = "sha512-lwc/dL93eacvmm7uTM+QZ5HHUniWaXu+p49rTN1Utg4+dGx6VeBuJ1pg5x4/3MhMeKRPiwFk3WSacazSpOI/nw==";
      };
      "linux-x64" = {
        package = "@github/copilot-linux-x64";
        integrity = "sha512-6kER/d/7xxyoP4wF9k48L0KIY/tyDLESGFpcKkVebzTfuhcwQhJx/E+XPeMupWJxdSTBRy0/D0eLEjR27hnydA==";
      };
    };
  };

  # Per-version, per-platform native amp binaries. Version list + cadence
  # policy: see the `amp` attr above. Shape mirrors copilot-sources
  # (npm-platform): each platform names the @ampcode/cli-<os>-<arch> native
  # package and its SRI integrity (consumed by nix fetchurl as `hash`).
  amp-sources = {
    "0.0.1785701947-g840756" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-hoak9ywbZy54ap8khgjreIcKtnwq2MoMyo/gCpK1Bych61ExOhYAWyPhCWBlSka/azVnTijjx7Yx8DXWawOONw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-7Snw6Rx4nOMwIzppP+Y6fx3p16vHQ/XMB/W23qqlDb42CQszTH7GzK6EZOKjXzZ4O0jzRj1cj6SPaAiKgNo46Q==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-u9a87RbZpyAIpCrntrEJqS8q9ZgWkdBxVAWnCVV95jiBiQZHePrqkyFVxj5X01+BevkQGPr4cVfRh8ZstSj8TA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-+s/Zxrj4l6X6hZTb4haXjmQEdtYJbCvAE2aobLTlramI295N1C6WpdqAbQw719ViVWKbUpbCJEes8Jo/J31JNA==";
      };
    };
    "0.0.1785775571-g90a48e" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-I19ynhL8waW6tSrKEGg165v2WsNzw088eJ6TAzJiWucQfGwai+UYplwwLPK/dRLDhVNhzTQvaDV3PBsex0E80Q==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-xmHzEGfpWFa+177/P/w6CaPwAWwGUSmgnrBz+HI1ji5Ht8URdIZ59c/KiemZUAeu6ir23O67ptwwUbl8+851cw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-i/pQXNmQsvC9vZTikNne8ElhcwfEpg5ZVniiasz58BgiFmWSuh5/Og35s180zUYjDvH258ADYGBpVtqUAfgQdQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-TbFMJfEp79jCxc/7Ksy+qxm/5E17RVeZafn3m7sgQuvLrDG99e2tvpg/+2ZGKuLi6nssys4HC91HwDPXHUhI5A==";
      };
    };
    "0.0.1785875347-gbc402f" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-GdCSTYiX+OcQ6+IyQZwujLKPhIxhrP9jjc4zHgFqyGszDzvIAro0YpLsw07xXZtIAF0oyd3vOxuG/gyfu84Mlg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-ujVkBb4aYhUVK4G5pZfrUzRn+PzTAd80ro24yPUpAaLx2TCJUsyfudIlnC4I9H5NPga7mTFcTRMO3jmvT9xM4A==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-dwoUZKQ2EsEjjasw/nJzp+gY9GjtxPRSZ5qehC/8YAsozUi6GdephGMMIvrUYSzlTbeJ05K2FaTwHbG9/xqXCg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-yBGmp6lj8vplznrGLwH2/94N1ex3tMtNZHHja/p9J21qwsnjf7gsZqn8H+BZHrrZcpdOuR0YxQnoSCJ5DJdopA==";
      };
    };
    "0.0.1785961745-gfab117" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-73Uaz8kL5ORSUVBVYVgxCXcKs794y+dRW/iuyZz1Yetfsv/GXH2SV8DiYa4gxqkGIfJuA7y+FUH8fDGszsgmag==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-xSdu9ctBTreszGUBl4HNjsDjPamn68Qs8XFWKhlIE5R3B3Ql2/loJjiQON6MfcMZzHkLL4a1WkzFHz/MlJpiKA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-3mqJPVFJ+v70KIhnZmhu04IPxMpH+UqdZLf70DPvfZhP086Filnhr0jINkTEfQaiBtMg4hYVA0lj/ATcPypUEg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-viYlbUt2VOsOckbInSHmHbaPN+wv9Fes/zoi2SB0na+GuADrpz4pMIwY5UZTQDQGlj8gxlEDD4Firya2MAJqJA==";
      };
    };
    "0.0.1786054439-gd42f19" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-P9HRIclu/hyf1CRtYXeKGZesNgxTriYDqa31TNy97Y1yeF8xmXZJipzeCMHTTy0uFShYJmSaj6CPiSQbpiqCkg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-/Ny/xfyqLHo7SsZhd03INXEtpZPdNA5gAc09nNsjIX2OnELN3VjolerACdDDlGAQLwUtTpFvuly44RDoxTS+0g==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-asMUjZEDoVLO6XvwR+ONpi1injEhN+KLsBfO1zaIRHU3DNQTjT9s8DB7SvBE+ul3Pea+aTZq/s9j1DwnemxYDw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-gP/sSSsAM+gxqkOjKhs9NwtdI85+Dw9Wa2dijS1fQA6VRA6IwEBJO8wA96NpTA+AGDViYzviLczr4Tx7/z/X0Q==";
      };
    };
    "0.0.1786133514-gc956d5" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-mm66U7pUSJQ9zLcnpTaHmjXeeT8zQstMBPtePawZWdfKhuEqIBEC+S4fmgWM5WR6xLu1KRI6QKE6IoZbtX2Bww==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-xLf9WPG1jtDxPcsqroRoNL0asvcY0qvUTxQV0hHOp4WA63AgMRnY0+7QVdTvy87Sk7lhrMd4zHCt4n6676MiaQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-OGUZg+kW9U4ewAdRb1CibpXMYemIuFAvb70T0fb9+aSkLsZYPI3Cc69NrvN+zaZJvl1QhFH/EM/tOzvzSDQEMg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-SZJB9UowSv3KYMDoiVXGxYqu0sVmiW46/HgndxDXd8OI7eFi3a49TBfLheWO4nqVj1Xn8eat6OuA+kxtDTQqrg==";
      };
    };
    "0.0.1786219538-g8a5763" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-qLXd77VzE/SfcKrFlAnM/GhyY9LHozAzDc5UVGhbcDTjkMn5SvCOyUaAjYfgZsfxsEQ087U2e58NwphcIA+3GQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-Bdub+yP/9rXquQAQHCHKlCd8sP2qA3Nr5b1zU+xqg4jlydf7FLrzmoR19hSrpdLch8WseM0yNih19qPH9FVD+Q==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-IOatSyKYQd/RHwZlbWZNWb3NTc+igO/+ZUNZ81depHFSG5uxAG+R6DnudfX7bbABKLJPgkHzkMVie4A/BdQKAQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-XlXZF4vYojuqk3pMpE9x+TIKj4PO4RYG+XlhKYZg4QBy/odEbQcPrHe8ADstLH3y/URitiFZUhrIullrUMkT1A==";
      };
    };
    "0.0.1786305972-ge46792" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-69B0NJrqTQnW5BZS49SdONlZBdopqWrdaks8TOWlfhbKvaSr8z8l/CCzydN3JqouApelj7IATxxCCobKMfSlAg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-f7CLvrYsCGWPlsUGpIfok505G+RwgX+aCO+2UwisJC+yO/3Mkab4Nyp9JLoF+uCZjlKbA2qT880RqllNbfTa+g==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-9jSH3oVrXsygCo30Exm8H5JyrCTG3JtCk1wWI3iZHImjAeCmeukj4xoHYWV9W9KBkD58hDM3AK3+b60iikOD9Q==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-ca85jl5W1Absb0D/a5QhUshvziNf1wkAAIys7JsM9Jx3GxITqyv80IV0V4TlnRbSq3iDmBZ6Mgbs0ACr6uQTEQ==";
      };
    };
    "0.0.1786403920-g1583b9" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-twKoEoZqxCTVcIGK4laTSRQoP11dWa8+eCkKnnKsdxv/LqQn1uJ2eopftzcz78l1mWqZc7eLNzBERvY4hKozJg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-iZENz7RMcZzWW6DP+umxSvDaERUW/tjRtj+DuU0cLGieTqV6UtOG3EqB08LqtxsE97nzpmNesiaIENHZQV6Gyg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-hXZuMTzADrXv6Xy8z89QKft4RhcPh+BYo7fWEhZoSoxAk9tSFytlxMYHtQAEYr2hY6k9eXhPIZ3JC4RcFRmd8g==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-wDcHwa2LTfVWz5KM6WrfBRXpdyozJiVhBFPOHqCrjfeuuDb1evGOTe1oNeEH6VhqbVYahV3k5GBFZPIEgzca9g==";
      };
    };
    "0.0.1786479162-g7d4a99" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-JF9Ym6Jc+4sUK41ke4xoQ5/ZRna2jHd+gedg+2HCG0Sm+mv6ctsV4ZIVsFefU9k5pBlN3Z7CM//R1nOqnwfGDQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-rf0HXBtJTkQcwZJGCmX3nhffJr7SOG9sh9oo71RVcsfAYFBjJvV+UisfF2hcmmqwbDEuXFuZJPLLSTZ5dtjRIg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-nHGNKr5jR4LJAU6ChZk6S8abliDVB10SOXdUBFf3Ta3gngFgZ7v4ZKyZLivSXXwXRby0FNWlaSp/FQ0BlwFl8Q==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-kpFM1JG038bNdjr1R/cmMTV7EeI90JjWbCwWTSvnO4LLWb/eTHYtXilxbgFDL2uhaTJCtSRIp619FFzNwyeIFQ==";
      };
    };
    "0.0.1786565549-g82d377" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-7iJOMF85uU1GyeH0FJ1UwUDb1qDc50U0oB+KZqPP2D8pHAZGJjkGJuj6K4E30Soo+8zTuYPkF0P+fjqYfSQQ9w==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-zLKYoZFR1Yi7r1YcZ9/iEo74y6LW6Iq1PCl0lVUCJ1YCngDqoxifPbVEseGCnvQIpr5lgYW2prt4Pw63nPsppA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-vRjsMOYyHTZNsH9lwd5xXf4IjSsj8f2up66MggS3SKr5MH8x2tqVGm/gN59m+XwkniIbS3OA+OKBXlWzrFITCQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-ss7e+K8CLu+6RzWDlJIQ+PtvIPtJ/fCg8fu6ZHeyFUF1w843bPSvrXuYz8JoJxO2aEnTVcc6s6tDzshpGVgfcA==";
      };
    };
    "0.0.1786662625-ge56cab" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-T1p5yzRd7x5tgckANfR4il6+pT5jnJ6dr5UqAqsFpV/xK7EMFBpBaJgI7LwJ77MyFfPnwIruThQqids2XlqCPQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-CZ4lCe3MdoQipmXG9AAcZhOp3JzQ7mgrMhW+myxCjtN2fVJh6oYVICZ/99ZUEdl4F0Sq92Sh3DeE6EZU93571A==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-BJQ0lkJZwReRmdhT51CRHH8gkKJTghb5E+XVQCCHx+VFzULJP6wHZEK5EQ1/WwXpKGHp5HDQ+4+PU+mC9ubYCw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-5Rl9MsJa1WAtD1ymdvIOMV0eXls3Vh85u/CQPF68jl09gV7MzCrkncviePnOS8hrEdaGR7JCGTNBo+McPcXbow==";
      };
    };
    "0.0.1786738049-g32e30e" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-5MnUBesaUbBJFiBqB2x6S9WC7xzVplfBf0dvFH1+I1a0VOg7DjFUH5tQzVPCFfQppX4vmkOVzj/VFzjNCmr7jA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-KmnDBoZvTrYMooR9VNz5yBoY0eHqCm2E6up3hvdA6dvfq4+y3QSw54Wxt1agW45cNXjih+xx3VNoIq8wRPibkg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-YF3eIBLWQJfz6dIVqv93ojiXNqyc1DQmqtwZy2fn3bp0Y7Hf+Zyk7b86pEimH3BEuLB9MdVPVKRhPDlGyJWqtw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-iozZsB7pw5NF4DwsbLvCPdGrFrhWsgClKEDjWTEjKaKEwP/4LmV4cTYWvTSw3kQsvt2W45/wOlVV9RL3xIHYGA==";
      };
    };
    "0.0.1786824065-g013933" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-QBdL8CHh4jwZ/3x1JyuILlk97Mur6PNOtHY3XcqJrKWdrnfEpXoVq8prdeb7X603w0KnTYVauIZ/TMA34U13BA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-z2Wf8oAl5hAch+PTeYdQb4Odb375FsUv5xX5oeK/+cOgAuhRrXPfzbYOk1HTJQNQhAiaqBNuZiI2USSsczIOXg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-+p8QvOrqd0se0Vsq4d+AZ0BWeNHfoVpSP6MbwDRatfo5fW6SK6jRYj8KICDY5VP/t31HMBD5xa9Cqb681jEQxA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-/in0mo2k8lyOt4EnW+LnNnKM8GgCcp6HA2LOwigsdwp10H05zo5s3A4rQ8/pAQnkIALt/eeAvhaGIhQEqpqYIg==";
      };
    };
    "0.0.1786910444-gbc03aa" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-2KdeIAW4K/diJ5LOrZD6twfSLeiDv7xFdB7Rxlc1DKDAak3gG/GJEItdlkwW85fq2btPprD60Znzd02SQq/0hA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-Jk+0zCaAke02YoEs7H87YBDDF8dJNZWolQzSuMTyNcHBNqstA4HnDTPWPXstNsrz04nABYMqzxL8bzaiyyt9Lg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-VVpihV+7URLA8qEU22Fl6d6Q8TzYykcOkFgSISM1gz0g0whpWpL98C/vB4OrI3z+ks49VI5SxEGS7i+O+aV2Ag==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-46wzHcadGCwN11cMTz7lw4fGLT4H/Jdfou29Rxg+0tkkxkndwGj+DfnhzkoBLRMQNoGzmdc9QIFD51szbTJhzA==";
      };
    };
    "0.0.1787001563-gacc318" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-T166GaLHIKsskJ3oLhHQpKXd0Zg5zHpO4aTiETn+lAkKIMwhwwV4sAxgtrQFbib8Ez8VsD2Y22zbdl6oQ/iY3A==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-+UON7vQt3WLGwiuEyxZgNzFXvDrxQBjlRnX4XwX6JBG4E3gwa8x2oFyjlQbb/7bDNYeMTB/s1M9P5yWOixHVKA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-yV0M2agVYR03OZtc3JbyCG/SK34Nw55QvHGOd8f+e8qAaLZGLkz6hL7zlEfjR6wkwJcT/McJ1PzUE+S1A63fsw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-/uSN7GCOwqs29eo54VIXwq3WN3fUbpnQW328JLVCXIXghtHKrCV+1kkvddfuEUfcJPOIi5vy6/yCc6I6E9lXMQ==";
      };
    };
    "0.0.1787083307-g3b8169" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-IiGR2sP1DQPLGYlyejmLNB8DOcG9+QYdSkPqTiYyLak6IutBhP0Ak7z7cYrBb2T2FaLb2WxUqH5hXc1IWTb7/Q==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-vBhHT8+kDE4oCSQXrkH5D7Z0AjQhEgdUzOrxAKAwAt1okpu2ItNSI3Uj9F9HMkGFH8N8qs6pm6KNzpaADcwHOw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-sGxtDmdSPKDxr6NoDjIf/yDG+na9a+hJwiNqFTsTmvbMHEJuE2/2WBWnxN41ko7n+vmtm7ZH9Z9o19tZSYDFpw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-qlQfF6XQqr6DOXG0O0KblzPQGsiVplIn2QimXvOvEB5lCWj0x6EAH7ZyrUPsZUqiiLwL2d1QTLaqygFhBnXbvQ==";
      };
    };
    "0.0.1787175608-g1d824d" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-mmOb0QWa7ChCRWhT7dkRvlXoAVi8rup20H8j9T4XcLFIWtsm72e7opJ0k4KyzpyOr9d3Ib60DUOwW7KGkyEP2Q==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-8n5zd96xfHFWs5uSorziV3PpfolW7Ult4ncEIocJubWezP9NFyIt/EaD7UrhQVlFRFUyzHtMS0JyL3Nx4miNnA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-RuTKI5s0k9GUC9NlAqNyZoS/rv/anI4pJG1K43Rm369aRkmu+WeoQ52qRfkm3tgSSub+MIytlIC3ywTyumGvCw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-bTYAaMX00xTlNK02H5C+ArO032BNjwdkvOrZ9FCroPyDwtWBosUBOHA5MuXqAgwEz3rJ+pJPgktH1xyLxDd8Ew==";
      };
    };
    "0.0.1787256233-gf9b5cc" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-Qqc3NxYYEIAaBVl+8PMODNv4tbPZLS06RryBM3dRjxEoNKVB7adVUyZlyj0MV7I5EPqEeD+oAlqtfyg3mQGjsA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-glrLUBgC6LskJLFhdSjnQIGDr96mDER6qv+0FPyijRYInqdt9jR0TaPRHLC3XqoXs+LLCZxKvowqw3E/kHepVA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-uKQe/ay8sZ2B0u+rpr8lcaxVIYUAPH+6NPGGb1H/X5vgqm47Q4w9O/84Rr9Ad7YeKyGpQlfJBLtKmCQiSTwcGA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-IIVzV85hdzoEGM57m2j/ryiEN7xmQiAl7bMkegKlrcfr/rM9u6DaoJsz+gAns/SPhJqpo8/YMwNx6zydXIU5mw==";
      };
    };
    "0.0.1787342526-gc11bfb" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-G/VoWXH4+gv0T6z6INml5RYcbvg0iCvOAOPgjxWCf8RONCCu8Y3XgI9J705SvFs7Af0uEF6p15rEoo6DT2yxcg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-6HNL3/MG7Cq9WiL7TwU63leQMRfSV41o+V95RWzDU8kFq8LBSCl8k+MQTpYWLs6wh6R8+fgDOFMzb3/ttJ8aZQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-u1k7fy4rYxqRxrj8ADMWlpxjZOdcVVTVz+B/+pdPOrzsbUYhO2GbzXVtgiqHvZz/VzLrNbeqlE6DdNpSzfqZ4A==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-ur3AhzIyaQAzjZ+3rYxgp+pn85exYsx2xaVccfPx5rXihKEb3XdP6juVvJbC9Zl6mM9qeDRsM++f+4t8Fb86fA==";
      };
    };
    "0.0.1787428878-gebb20a" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-QjiORZkj5xJu5k8oAKmErdPfh/r3ph3rQHTL02+Z2bGiS9/fCu9AOAl8Leo2xcpBVQRgrivMsqG9sEIqIN+1Yw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-v0Syo3p/TcMqM0zZ7w0D+Xn2pHwmtNFhLMejG42wETZpncBC24xYlUYD1+1SiFhV9FnlK9OLKSaSufxaJbHoeg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-hRgRUJneaUa/JToMKhzwiy3Bg5qeLsd61gLWOHcalDb3JMl5cNJZYnHsJhYCtkm+1B/jTLYRaenO/3iVDKbciw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-SeECGcipMqu3uAVTsYcXBK7WjO0YSM+1dghLWPlJlEKv8yOr+dgkD3cGRW9TSouGEUJfcdfHmTYH3WsDE7DNVA==";
      };
    };
    "0.0.1787515258-g1cbe6b" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-sw7p76nwkJsqS0RAMkFvNgA9fc6E9+Szl+tWnH0DYZoW5wTDcIPt3jO26YQXeCuDZpGWtzOgT1T610gx5rYu9A==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-x7WZZZZsxdRB4bnN573r9x67QmsfiQrWQ8+p+iQx848AVlFcCxH9hkPC/y7ItsvBhbjWEOWPKgil6kBDXB+DfQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-/3/WOCTCebn/0oLPRkmV1zzjlyyDm0YdRICruHCBmA3+9UvKhjn0UdS/UGJNhTdtCfNtYp+BmsAb38gm13+Ciw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-RLrvIebNvF+tPUxdzYoaOaSVkY5tpNGv5lZLi9ypMfrqzRbGZ/T5qtMAHl7wq70Pz3EjXNaYzGG4+3SrCZdu9g==";
      };
    };
    "0.0.1787601851-gbc9885" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-Ky34GlZuCj1CZ6ImhQZLSFzYSGL0XmzdgUGrhwvryhL+yTyIbnZHqVarwkb95meK5SpFdffGdXhrmszWCmlYHQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-XDKBIqpWY60fN6GfWMm2AVkTosoSuNMeqgtf/gUktegZvX1Vh1kXJUeubqASp/Y/iC+J3LR059Ce8Ax2odDkDQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-jid4X3zlh3HYowo6lVXPIXp9rswQ+XEQ/as/GZeYFLmAIS1vsHGIatCbiU7yTM0zzAutxAB98ebQksPAa63MAA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-RH6XNDM+w3PhjGnjks5y3mKZRIN0T9EN6qI17BOW+NVQRCs9EQyehwEVO28ke//5pkxbpBEVwTM85ch1reTI6Q==";
      };
    };
    "0.0.1787686574-g5b2873" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-o/C4B7FhGzeYH9x0MhWtO/PUFK476RxL3ETASPqEdXsw6kJhmR9321vbKcNBAi7N3bFJmeLp+c2I+rqmX7zoPQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-Id1pWvUjE86xOMthCCPIBrVDaVZ4LLU2jYGuMDvRd46PAX+Pr4llyNr2XzaUSZYz760R+SAH9TedlyGaSp+PFw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-g6dmLPV3XVwasWKLqkcrD7dMVfwe7CID9o6vLEf6tYdYK/OVdmKtCWs9AkWAK4AR/zXDdUaeIGlT0Lp6AFWrwA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-1fO/cVfbqkMk6U301o+rFfP6uvnLNXj99rxSIM1jr8fV9paGRwV7IT27bVGJNHJ+IEYvRg/aQ3WLSEwNAVUYAQ==";
      };
    };
    "0.0.1787776913-gb1a751" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-Yg4il4ctXybTVJcIW8Yznt68T2zaHfxnOBE9XhU30+jwcqxrtipi0CW8iwlKSpQzCrIjLCvd0LyG+0ueTU3LWw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-fZ1ZhjkIeHhY4EZKPrJK6hMCEWN3XWJCeqQDApYkI80xJg8iLEbPLsinxYSZscXBZ8amhFeWcXvE+48Lw0CQ2A==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-SgJMDv5UkKmxVs1mNDhuVHYy7sjpy28ShhGO3prgwoyF+5vD+Wtj/0ovjyWQRHTs0NyflQhSYoFWndk25QKpjg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-Rz1xhZHDgx+/3srwfiCkALOr3XkjMfz2yRbo3AUeHz7Y19HP7Axge8FbolE8RjPEN2Qu33RTVyawcIXsW8kPnQ==";
      };
    };
    "0.0.1787871856-g1d9c4e" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-SgLf8jZe9Uf2lJvg2D/leltLqIPxaIQOrpbuqsIMNB7OoOxvKQhGDAxhSf81Hth17eQ+reey5p6N0NWIUdOrpA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-UqXB14bQMyM0KM/gS4pMBV5kpvc18tVgi8Hfre+D/ZBkRqHQekjmuVxTQPxeVQysv1AXPo9Gilc/I8SRvG9mrQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-yJvQLDnifnFZYwCBtNlYW/NEwPtfZNiRGUaaiXyEb/xLi2qqqkxpdAOfjDvy24g0v91+TMrgN6pzI4m+yDTqWw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-CVGybYJCr9E7oxFL8z9rYccRMj+sE4aZ1gAc5IGb1jCDnTWpGcJTawOsDVElnzTpc+jHJFvhP2dneS/FW0fPkg==";
      };
    };
    "0.0.1787947269-g83b159" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-+BS7ZD54K80n9aQHRPnG/+Zm1wHkQ0P8Rd7+rDqItf/pDI4iJLqUz4oPF0ZLGBn/DRPqWULBOa8iOQVdobRgxQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-S0IoIPwVO6MnKarP/KxZEzqDMHGgHR8qniG6RyNYQVMmLfk4MuBE6pQLf2tpK6HMpuW8NtcghnQOmgUTJ7iSRA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-EDiLDkoCcky8SswcU2pptPiS6NsTDQ5v+C9IHnmHkVs0IZvKocKLCgGF5YYRSxl7rTtTlZzuPALl0JEN6wWD8g==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-jAF2WhFK/ZMOfa+qeIXnbbqz535qJ8XvJDZbeb0V91yxwkYUrI2WLM0/XP/REot8CD4xzeyGEyLOdVBWLjDSmQ==";
      };
    };
    "0.0.1788033637-g4c86ff" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-poO7RXWbIbAFDxU/DJD7R54Aj345l2SQvb9qR6XD1wWRwZXxdZuMlom7ADpmnw07LMc1HEa/Myp0ShP8x4J3SA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-2c5c1gERpZcpsi3rACBQRLuHLOyHnCHUwoqDKO5nM/ZqNTuHOkqnuqPMMkxMwgR6TBQ9tVrcAwKhugQ62DfhMQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-1lzBTJoGVsCfYJ9tPHKAbig9I+vW+et1XP3iUqwxvoaQaIxpxs/06Gb1cQJSjWqBEnkIQHVG0HCjtXTTioLakA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-jYUD8snU3u0PeqlTetl1+dxWLOa688T+6TeHrm22vd+CGL493VKuar99nJ8VnRFVbt805TZ5zXJ34U9sHQX/xA==";
      };
    };
    "0.0.1788120033-g8918b7" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-CnzFxP0dRB/0aaJY3WQDuz9Zy7PuDDcQSVWb05lkBjHQYKnC5bY7mSfsp3hUT4ItzJpAYuRMeEZfDI6X3ICmag==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-x1aJNIIzM+aY2Vvqf9XrLcitEf/ZtiJ7hib7+Lc+ODoN1TN+p5taQKiiuCvcgnnTF5hxId4m8vZnDKWkgvhMzQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-3t+rqulAoRTo8J8ox7d8tpDz6M/PbVH+9AwDYjl3/qJoFqTbkGagD9lN2Jcw9pSCMvDpMk1hxSq6YPPPLKTnwA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-ovwkij7B0AQ1xlWHt1X3HuPYQvjDey+xwmauG/ij/mBzraSXSZjGlO8uphrfZb1fY0JWGomv0GSJr/BxJanyTg==";
      };
    };
    "0.0.1788214426-g044455" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-PunWZsk+ERCpZAjtLQ7l6R3TEXscZGOB3MVGmxFtgAlFTfNfGnuY6smkvIwRRr53bg8zIlWiGwC6tV2mydClbw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-nb/NZpVQVuDduoXxvEB8HisI1rIoMGWtvzYO9yfbbzVJNExu0AFo0rzOyWMl15uwPohS2v7AnqOh1/je2Gg5Iw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-ddpVjFfUnmhH7Budg8BeWfDe7Dka6UywVpkjV3/K6gS/vFBaEyOmWBxmIRXbL/H/rFmLwohoHYfzDhQlJapiaA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-VInGiHpU/JHod3OipUcZH17dAbV2TYMqO+MTkTddtBKI913bjB1Ojb749mccz4Mfb3Q7LXJ1kpK27+Cyg5wUyA==";
      };
    };
    "0.0.1788279758-ge2ac2e" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-ssZV8DHeo4QBpMKO7DLoGOhirj0rsf09h5p23lpBkgXjJAXQhvGrXRWe27slg9iynkGRoprHhlDkfxayMLlRtA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-9UjtdB3I267AjLsEgRe1h2bwB7FrXMD/qbvZrjHnt1sc/uCrsq40jYc0eHfKfhDdqs9o/6GMDcpntd70omnMDQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-w98CkI8I1XW1g+VukbHVBIWffqE5hwxyJuJ1Shij9lKSlu8EjlKnqZNIRRgSZUhl+SpCp5ZiHAn/39Pn7iUixQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-5qeCduArPHWfukpXvOkzn6DLR549W+8cb+bRpvpSj89Jztro/+xFD6Gsk+c89Cfh1FcmbO+UPDsSkd0YHBhQGQ==";
      };
    };
    "0.0.1788367255-g70055c" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-zY9IA2n4XdsEz0DaTq8bsCNkVRaipnowU8qttXJJwpoLlEBe/hH2hUrm9slpfxroMlNhIf5alghkbNThYro7zg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-EPgMVM3XG+Rb6IxeXL5/DUVWhG3gTimPg8A67OemWuD7+y1vI9+UiDCOX5pKZxhTGVCLkbs89DLRrAJv67WrZg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-AIVZ9IAQCzA9KWJUKSXXzvbNrPk6D/XrX5mRFpHsZommbVdSNyOHRU72fjjzcmUEGwCUltTFAQDcaazNjH102g==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-JQLaD/ZHVJDlyMx7j5x6lo2h9Nud5r5vIUpqjPxI/o2s5u3EOoLY6WBQEPItoIf8z6cbLoBs64AeyIMsFMk6gg==";
      };
    };
    "0.0.1788465626-g21374e" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-6hMDyizYw/EcELdx0K2+cJQxgw8PUdtU/uhoMf4qT+LHOhOE5OxfQr7GYZokFvT3vdFgu4WHz9YAqZhARTUNLA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-zBpbPzqhvVI6F1BxAw70Wx8kl7UJYr/3znOOBqynDlu6w6xkYXOi7xHJsCodtdw9h3HDMLtHVfhhPKcX2BttFQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-Ix0Vno7+OICLlZo9ZdshTlS4TMCIVugDQfs8Py4/YUmxCI78FxRzYzsMqxIIy3PtsgpK9zGWN+VjOXQOGMK/NQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-tUMHsJ5PweusAU7G9+JN+SuU1i1jkzyzwY3sfQUeWe1IapgPrFhSIhNQGtQQPWIt9fWQ6qQgX+iDYH5kvfoWuw==";
      };
    };
    "0.0.1788555400-g0eae53" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-OxsNi0j7dkCRRLl5xde9idWbucWL8pEpxoP5O+QosU2rPQ3EaPuzNbGjaQRIxu3JuCrnWRdPMGqNKQUAjLxtdQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-oLjtr+j4ecEA5WoETzms1TLYZjOu6lBeAONr9vAfYZTr9PuSvFMnwCm0+ZaztZINDbatEV7hNMZ4rEAUxsMYag==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-yp/+o7/zs7WCawgL5lcMXlt4v90zS6RWj+VJQcugn0/vXdn6iu8bBBaU1lKczaLFjj5oKtpfvTBNBZINdVfoGw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-3YeQuoNl5PJ3hCYiPk3tAVM0ryGusZ3ROtnKT92GCC4UN5aWNS43qXFi6tv65PsEihHQmPZ994KoWcgljQRZ3Q==";
      };
    };
    "0.0.1788638425-g646a48" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-Yd+g88s2/uPx3Xk2Fj5Bic3r4D/NUYLlPq6Eyxfu30aV/w9SKVteqwGxRoyEeVAhtxV51ycG5EogID1k4d9SQA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-sOut94V/ChL80kaAdFg5llf/7wHHyyvZWwQvEKJLoKkiexZD1ROMOcHXuVHLkW/i4hGiHXv5QE+BhJKaTXUcsQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-A6bAvg2IcF7dzHJG1R7C1hee7itQ3Zjz1WFlQx/Ab5lrTNxF/D7DoWz/azKt15asiZ/rRWFLVR/Zi4pAq2C6KA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-Imj8unJKsz5Lc9BmNOkg5ixvIB8cK6bGBfnFhnSsDDjxQn2jDMuEeVK4KMfKHM/Mcjsal/6XI8dDc7M8fKmetg==";
      };
    };
    "0.0.1788724845-g756d1c" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-VpFc95yz2LwCyhYQCIaBwuBuanwoDMOpfE/S/VJ26/hTw59Zq4azXrE/Hog946qOMejuCo/ywpgK7yyY2bIs7g==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-Eak0vwg032KatfqM22OMxMZgzxIENG0oT21d1/Czfis2zs8yF5TmXNeooZJPH0KikpqbUQeQXR5kQZfJSVsPqQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-ThELpvILY7FIw6F+Ef59g7L6XfLMIy70jqZKrDYebMlYEAXHkvLjb9VlHUktPjEET6Z8cpCkQhkz67ucU4iK1w==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-UZdXTaI5OnjWI5vmkTjk8UJLqNpKej4XmWGMfYnZWCeeSm6ziRHZphQcC6WJhAUl6Eoof0Kqnd0qGz7Btgv8YA==";
      };
    };
    "0.0.1788811227-gce258b" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-9tvxhnZIq/wVmjIrGZMvDk4XNzGneQVnAdfvwDcqA6EmjUQUHu45y9oGSuOPOH8OykDIQLJsNgveRefsZRV/jg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-SxzGXm4WVxyrjfnuoJYKNI0NSbGQAHxcCQibPYN61l0VUQAamo002XYcTTub2K0j+Rdu0QZDkFPRuReQcEEeyw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-HAXy6mq/24PZQQ/nnvGu9A4AetgSJDWBSK5FarvX7ysCVSEBsH5Rtp+bI2AiG1o8o6AEUJptS9p85ETzWlCRyw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-VAwkFpDtr00rmYp0D9N6Hx/b/576e+6RBVX6ekHb9zwL+RJucGfIAJaqSUqxUfllmAK2pYrYegrYsq1QboOrKw==";
      };
    };
    "0.0.1788903327-g45e79f" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-4UpP99fCSkaEhDRKkNSWfuDkGzQJOfLf6zWkRITc3mPrvVbSGuWHyE5KZzemGNXHQo33qEM2FVR4hjdbeBUMIA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-AviW9d2gJyJyjju7vMyb+ZaqqD8Q4qiy/GeWhbY1b+m8u3QZnrzFrc8yBDKkcs1vcm9bNtbM9vRHGKHM6rZLwg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-DORq1vCjKCWN/QEUXtYViSOFa7JEYrxLey/RmvCNC8+GDl/tpw9QbH1pPQUceVZTO00SnmqBy3s3t58qsV2Jsw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-AysPqXe1Am/ooARQ35P4zrpawzGe/ed9NZuaxQoMw1A+ZDtXV/ZEM8RHpTNGGg3yBBZ7yl2ZzkIvfnLDwtol6Q==";
      };
    };
    "0.0.1788984043-g8be0db" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-RvR8oWx3b3SwyIoXL9Crbj/vS1HffE0Z/h0z/xahNSLaQWRZiVBS9k2Z49eScuBpuRpCxvZyKqIN7reamMwc4w==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-C/MsqZnJKlO4G3bXmjvqmZYhdlTPI73Dc+4SSrSEOzCUE/fQCKu2R6V38xiRh71eHWJBYbiB3w/9178Fsk43ug==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-Xcf96vIlPHxdLPhn8NO77Uedmczk3Gve0J8jbS7IXI/CAXVk/dBiJ/H14czu8SKDv6Zk5yBOOE0otBy7iZg5AA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-vo6mgVPfWZYdikYYijNyolfZTRdcT1VqoMaO7OtHCza21J2y3gBolxy5Ydx/QXD19DuW55wndPu+1fkoaBCsOQ==";
      };
    };
    "0.0.1789070426-g45e5fe" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-yJ2CMV/TuEybjQxcSvB4zP8pv7WNsOD/gImtL8Fo4SlgwngdrzX1QSTdsDXu4H8zEyDeO8+Af6FkVIvZ0FnNaw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-TwhXtSKAaVbn6VIZGDjo8nx2xr92Tu9R3mA6g++YHWGOQZKh+Msb0jd2pEQD9HRbiZ/XABAYTl0Y+XBviRkTDA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-fkuCWR6iSv8Tcc+Yruzw27zLX5kxdgAMZTnS2IWcRe1MNQjKfyZ0jIyIwIN5xnspKAanZXOkg9j9hwkQf/AfuA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-o3Wmks3FY9X3CfokmMiRwUWQIfwQ05fMen4VuJmZWSbEq2rzp6Mm3f5sqbrBJcdLDDxScQnphlBoN28FfCGjYA==";
      };
    };
    "0.0.1789156837-g39de4c" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-HuSszjMPHsKt33C5qI2Jxx5PrZwWM0j7Sxr6qEzMI3CG1SESnsxoMTWOjpUCEN2PTqXo255EZnxCvbMJ6PmeTw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-sGfcdiZLRNyFu8DU0RmfIfvOXBLoUFsNeNOSzW9xBE9+oW4nb5dbEG107UG8QVJr6ygGC3iV9AqCoy1zBzzNxg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-ueGLjmIFLSVMpE3vrW/zU8f1trQz7mlDbYydcCKIasNOe2MHw4LLwzDfBRGxDjj2EMYiQ4IpYgQuIal+lYK7GA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-zN9UYfiNIV1vauHKc3e9JO/S/nrPqQvy4wXxN0eBabogSUgnRjkjeySMidEYco7oPdhjyj9VckeG4JdL5UJJmQ==";
      };
    };
    "0.0.1789253948-gda72aa" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-FOW9TIyWXo0R5I5PYtVasdnAsy3LaOM3KYDlKdZh+Dg3Ljtvgbm4KIVUzZd2ynvqindK21AP8zm/nVGhEjnNGA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-sAyr6ykjPHd/2NwdJgDdwbVrdREgifO90L9vhh7a+hB3P3FatMjhLTOo2vrNcuuaW8Mmfo8rHPd4skxpjoU0Tw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-fpWkL4HrfrvQyr+eo2ZNuOkCWoU1cYVGRkYluATWGna01M1IIPX/M1L7hQsN5H23f0tAEpLCM3iliL/C/fhdmg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-EOz5is0cTbFsUKle2oyyWektxkd1//QcRL1ERIx9DemowmtD/TVrPdFDhIiCLP0Fq2bb1928i7Ua2vTME9VgWQ==";
      };
    };
    "0.0.1789329654-g2cdf19" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-7TMTH7zn05M9bTEW3KMNwjtrCkLoP7SXzBpKzarQzfZfFYuFn6LCY39+HfcbJ8hYt1YfXjcfyztSnXn9fgJMSA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-eOMnKEKY/2oS9HzrcaBLLnDj6nljFYCB3yrnAMgriJIRVhAIvmsJVYxq1DGCMPANgsWeUZ1p2TD+xHkyODml7g==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-eBS9XshNsL2TK+bznRlul43MpvVHaCi+aK3s/AyvJJUjYxL3pHDPq0eDWb3qz2UyuJjw9HhbeH4/f9MYOt32FQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-f/T4aux3LEhvJBS1gU7Z8gf1cZO2ttTnw/rX0iBHlWMW5vO15XCQcZ4Yk7b9SWvBZE6iEKasidlkW8EavAstlQ==";
      };
    };
    "0.0.1789416054-g834320" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-DFBgXDMm0q3sjBxs7qJPqdpwzJh1uO3IU/Mt0eqGME2+L2DELE/acKZoTz95Wb1b9x+hkhwK6sKtgmkUcatlvQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-BldMGpgd37AI9Co5eP3H+b/4APd/6W8REp+NU31D08N7YMtSSGdM5sxNkcs3J8QnAkhs4Wpd8nceFRlW2Y5Rfw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-Y0PJXRrJUwg0QwrjGgnQurhHXFxCUv54ukOM3eoybeRrSaNuszNLZFzdtdCpy1CTgkpv9Olr278RogT44lAYMg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-Y/kFgL63rQwZqbGmGFnYMPdTd/huGWDCmkeTJl0hCsl+r9tj9eIMsomQunGu7P7wIoj6DQeU4o9KQtHyg4JZNQ==";
      };
    };
    "0.0.1789514932-g161c83" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-dyiGkbpdIyl88X7TFYlc5yk9N5tc8E0ABaX+C7P1UDVFnABwf4AXozh3QGXrpXj/471gekxrUMPaukxLLFoe5Q==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-MuLu1SgaxCQUesIgQY7DtCY5ppVm/8leaPYyqtWf/66SuGEeD3Ja9GBLdiNVD1TR3aOjoX30xx19f+e+EoUWHQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-Ok+ARv3cIkR07DfKup43PSJrTyxCrqY58Sk5wzFpV0rtdj9rtB9ZOwgh76rIb6p8WB+0glyg9as65bYOibx72g==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-iYTep0PnBvcCs75FZtMp06GfDanQ6x7l36Eys6/9XuZBs6K1u92/VW800gUDHSTSujIS2F0NEE18SHNenrDPBw==";
      };
    };
    "0.0.1789588847-gf375db" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-HvJaWcl+XInzgPe5lMVUxC3J6CTCRyLQKdO67CVYKhM0lKQ0iTfwiTna0cJz1A9gkXn+aCzIEgOIqaRHiobsCA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-/5XEaRWRVQLBjbQO/w9x8EbT2k99m0MdBsPWQode1yKSkHLCoCzKVCHEYXyafoauMo31/BY4mlrNVmOLus3UQA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-LyYNI8UD4NWBWYosAlQZMmKKdcwUPjcU6QklW97yZuHyqvqeL6nQ3YjGB2kg+UdAsZOf99r5fDGqMsX3mDBhVw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-4gq7ik2tvdLaPquB6t9xFk25vDru3ycIrJ2teFRpXFP0895dzrv9iLv3K82nKIKLkjttcU3fND20K3jS05/NqA==";
      };
    };
    "0.0.1789675234-g2899fe" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-8DJ00mubtIO/ZT+3P0VQHtPsqHiaRYTUsGVoCIe7KlnlcxIeHDRV4pv4xi0ANezEYs5EvwwA4kPX0Rkgt6DYYw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-1R4S6zXF1ldP2tHi/dPPzCi2zB58fAv0rwzmmtonsAzshoHQuXOB4Csc327Erwb20v5fA9K/RN6JnhxIWXHcFw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-4MFPsJsztGWdflOznIIExtKuusAZe8TLsaY4sJV8jjqxShGv7wnjDcLDhZIpbXbPuTDTT3w5yD+3ae/18Y58XA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-LT5ytp9y3WzZCaa0w5BezXtKlQiaa9z+BSLrPqmJ7XcCfLqBw5oyiwwRq0OaWZlPmjVLVlE53JiJ7TXmXvMtAg==";
      };
    };
    "0.0.1789764455-g07cced" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-4gA8PDY4QkaULC4RzUo63olzz/7i43pch/LXB/4xnvxofXqwyqHRPvPfdEAL/hNWg0Nl5AhuVFdxCQ2eo59JPQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-7wze/VBZ4bF/YbluP30feSV+QIOwF4oNChrLAdid05w0QLsSePTxKczD6nIIVWfgO3jrt6ztxSUMI3sICrrHUQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-hTENU8XCmqx/sEOfkpGXY2uSeSaoFR/MznUnPxsrKcBt58uqzl99ceDpEHOzyXMwovBEI2Cx/CpME3OBwZV/Sg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-yxW98kp4uBsyLZNwyYg5N8l+ezkd3PyPJdf+rHr/6rnO3YknQstTUGMNEFI5xzhSg3bEXrOfRk6wUEluwSo67w==";
      };
    };
    "0.0.1789848041-gfc88c5" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-SqrgOQt7Q+5hNNXdHL+mPwrgfZTmpk4g/aBWwXDA0Bm+koi/NFIgtiiBgmrn+IrpNXpR0ret3Vabl9Enb+hTxQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-g5kAcXVKML30OS3uDTVASX6LH68YV+4FaNjdo+PuzOfiGTIdltfW8w1i+hRQ5yKpYoxqvDVozuhAlFM8BP3HUg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-G2fXh0MnIL2WMX8pCrs3oYm2SWyOifa6C8BGlM2Qr0QKG3Fb9jRds59cdBtMMq5njY45QFMC16UT/p+3rkJPiw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-MlJu2BTMo4LMBq00Xg6SAEsaVnUC8t2dLplsc9rHP+oMhat4fdIm75cw2TCkAA9PXrhe9gl6091rNbQrkkjRLQ==";
      };
    };
    "0.0.1789947666-g0115d6" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-KYW+Kn1HSCQscInw8rzMiBoMIu4QBhXzfPsWPPjAuOf1LfujuXN+Mdh0iQPArfMarXNx/gWY+7fxIXAZuKvtJQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-rrp5ZDquE3ayDj5FCMw/GcS7Se4Tsm0+9YaGA2bi8XoK5NaRMpLte36Zp/7B8UumsX68gLT3ixamBNExZFvMQw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-Jpmbqh0WE0NIKwA11Vvcr3pOUrsqlEAhutdaqRbXRC5bdX9rgNA96zAVEei0CZKZqDCSog0iYCkLN0zoFMzGMg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-/FKju5Ia/Y3fvmYbGJOF/iZVllMbrSRDXQL0dQkPHSIhT0GY70bKpHbQcBNrTxP8625P5NeP+mhLHJ23vwQ02Q==";
      };
    };
    "0.0.1790029976-g3fff2f" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-rt3fWgqKt4PSJd+v47IEnPeeZ6qsDokHvROdznxKrH3akNvjE0rdJ9KRbqiOEdZSgQrfoPw9a+h7pBGgN9Xl0Q==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-cgq6yPFzHJZtzp5VDi/39E97iGoGzFgt9j+7k6iFJrZ6j953XVaYXMAYzVjxy3xmNRV3P69Z2z3V1LRd1UO6cQ==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-IxSlQ6hflK6KmHdoXP4R5stmgVj1zjs6IH8JcHNEtL3Qw01QSvYrneCl1cxVqrakA6htgOSKnY7ohfwIcyJWgw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-CXLlAeZ11RRfQOUWWzfeeh7gUihGVYtytgNDGyy2tLz1cjIfgFPYjkBQY6HeoNwAhtoZFnb4XKIuinkLQmvU5Q==";
      };
    };
    "0.0.1790113007-gc0c797" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-NUjxA6s682tqduCgo6vGJ+RLBh9+7PoTVXS+l86mDiBnGKSYmrKfSqtQlRCoysqeqaLL5DpZCkHPhpzGSNlCfQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-K5TmlsmZ+lFimLWppszblQguUjnYCcFCYUdtquIdZYIF1Ys6EBz0XnJsbgTJeEZXci8m9989GkQYSuzBoGKrmA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-gS1f3HG1RfSfb1i+Ik9Q1wBB+NPB6xyalxH7r0IWOq/NHlKQGGNZ+Mve58ARxpnPsKGd3krSWK5tbtWMq047Ow==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-2J0iyb/vu/cl+AqOkJqbhWdUmvxSH2EGMphWylIBgC4euqAgppmWbS8kH8xeMFafJlJtSowJPxCMc1H2anlOZw==";
      };
    };
    "0.0.1790179256-g22a153" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-TI9a7tD9f6JQluoA94LN7NTXrarIj2OHNkndJ0AMnRzXoXJMHP0WwWxHQXwfHIyDA5p5dES30rH9FXqzdEi86A==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-x1q19CLxgBatM7YyFTxgS8kDP7w4oup2nrghWIIOoIuasC7U+uVakr1naQ2hTILRRqR5yrEFKWnRtK5lJEglkg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-3M6Y1G38t2xfEUP4w+zr0KrU3Y5GEaYiATAJpqJeeXITwa8Pmcon/qHdd7QMbjXR93cqc5sS8MuZp9y/xXAJ2Q==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-8yXKEUd2GTK4WuyC5CoftcRJWGQvRrfhF5/b0glMnM4BtCTzX4w2rwJgEYa6EnwBVkRG0uyNBMI8TvntHOeZ2w==";
      };
    };
    "0.0.1790280054-g69c3da" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-qWkFSRhh4iDySR0j0+58uzV37UpbOqCrITpT7ZE4/jz0smQIKaLo7ztg1KCxuFd2mfVCtdvz3sciHRtaHKS3zg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-rSEjsBJEhvE6zlUC7BLX+f1g97B1Q9CTa+mEkNnbbvHkDHZ+Ld+GjaRLhxvJsi7t0s0rijKBLc9mF6SWM1H9ig==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-WCkRUH1O9Mb4xzoEHKeqm0Isx8bGq0c7Eq8OCT2rIxFSwf5qER39ms+/6y2/phNoLhCzBdPjs5Yht8Wgiq86aQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-w+V8cOznx5y00QtuI8oZyhyQcZZLu1Di3Xg9HC8lITp6ZD5Y6dBkJ1Rzrql4rZ6rtP5cpHoUSeqzJ7TOPYv5yg==";
      };
    };
    "0.0.1790366488-gdd50cc" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-CwqMO8DpTcCaol/rlQ2UWJGs8u7Tup8igcUgnwpJ3Pql7WvLz8NWQTeqdH82z8+Cka7bWjjN4f8JPvPeIV72nQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-WbnLBDl49H4gTfA7qwVF1RQZbk992K3nspD94TmutH0zBCMHO1BqdlDuC4TJgg/CILldkDQXcYBoWMGdHOeL4g==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-SmZ58W3LtSrTuhda/nLwb8/+h6mtQTtQJlWdnMciDFiF0yQQNZu5SxtsaAn99FvyBhnX1FWLhvZi4JJhKNijxA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-V/V8I1+32zN067xRP4i/7wkJMeTInaYRkM5nrk20haxs/Kll60qbGIeIPNbexJ2BaEFyE7CAdMU6dSXGuXeW+w==";
      };
    };
    "0.0.1790452833-gea4e33" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-qMOjPEVPQnHVhpxMKoXkrS9TCopac9CgWfgPueRUXtUgyaNoIaHO5d4enPmHWgBzYxd7lUVghiEEg4fZG49LWg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-QlLGVFf+WPYWV1YlYAH7SrneTwHkcX+2OjbPRgjfKsAeILRrVMy+jmob3gnwVva7uN6LynAgEfMA1vKSZxtMfA==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-L9mFWhFKm3uE26SGuvsss047qrvqvv6PGOUQrQ4Jnly6gZr23DfGbaI+5erP9iF9vyI5LMfIBk84Kf1dxZje6Q==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-/VVKxne2xXqEpe+CdWaaovN9q3ZoBss+L+7abOium4pxNENy30d8dIzeRjY46Yiqr1l+lW8OyLFVjK7xJm6Mrg==";
      };
    };
    "0.0.1790539243-gec0608" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-RDQ9xDVE1HMluV1yOshkisLOImaGDmfNFXUimKhhUdKXE6BXhkfv15noYt3yk36yeaGydQUbFl1PRmcT2/1MUQ==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-+ygJsaQ0TbX6fSv0Vfap7qgxVkhEOc3bCg+5kt3GjGap+K3db17xbuTzGVxDHffjJUQ1L8DhS7L3QguxNsmNBg==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-BHv4AxmJ6l45oljhDcEMS6E9nHE25aL0OYJ2cHZy6o8dBAE4xIGn5zFeO0sb0vNl71pcaH5phKFSjtuHzk1+vA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-R3CIkbfG2G4BNhJ5uklE2IQe9Nqe12aBX1yDqv5uvLTKLEmCLaq8jF9/T6mQXTLzbeS9PiggmgHxY6I6CDjWvA==";
      };
    };
    "0.0.1790625640-gdbe3f3" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-WN5rb473mBXe1ArYjPVUznfzilwawpk8U0SwQnag9iNvGw/oBmL+DBRPDv6YbF68X0jAkz5Hym1sPiGmEY9Rbg==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-iFqVaJQSgLzcT+qCCpcowCo1qRswwRbYs4hRh9CdcAhZShyPo6K6IFD0IoowAOV8sjCiATr+KSi59AD2y5Fu+w==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-/iG5wMvXtglDKkvPjuX+zzJjJKAgBYH0rntGhO50poPYkKkw7mk+NWRLYGwKfM3ZZOLPNaYB2qU4E4JUKaMMMA==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-EPJEZZAtzhUKbGiYF2aHlulFNFmt8DanF5eiNTp0gPpPHyZD3w1m0mlm409QCSfB7ZurtiqwzrBkrZFayZKYyw==";
      };
    };
    "0.0.1790718776-g48e450" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-CkOSWaSmbuk4WwI6825xgDl68hdiEUv35mXZkf+I3osV3Y5kHYc6nptBoxr/UClvClDl3WDSZagdvEIJAVK7Uw==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-IoqTaztacC9QklaBzqozfM6BbqDXCLEJOMAOK1Qe1JW/Lcifq+5J+zZYuVJ/7Qw2sYIRFHKRdJ0gCsfzjynJ+w==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-t2D1MQ+z0eMD7mtEIce+aGIOMHUtFJ3HEnVH+FVk/YzewJae+pDV7pQWRH0/LOEDcalzxfKl98ET1SKf6M6ucw==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-rq8Zn/ck+E8b21TUEv/Hn8WBCBq87I+ZAzI3yZhqUlrrZEy5sF9kpyEjJRA/cKYpimX8HQIdpkNKBf9pmXLyiw==";
      };
    };
    "0.0.1790798464-g1c0876" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-gEo8KJYp4e+x/rwtNOidZjADpOgtL/GdtOEGc48lGPBg4ohEubThhbGNIIvkZ8z27pj92yKurdqyutuPRIxPwA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-Ks7tZgD1cXBYNH2o3MRWeVqEQat5N9l/QHu+Mepkx31CJCrPYJ0rCJ/Bse7M8SkYSIVOHuZh3UoNT5Q1ZxzW6A==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-YzX63lKQwa1rJstCT3OIQd0/ibvw2Su7lb7gbLP8oahqAS5ki2/T1FVjtE6TFHNP2/Y2N8GZyW7oqiPVq3a+YQ==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-TszrUrllBU2WJrgCnE1sbBRUTQppOwbdrd2SRwKAac76Hy1l9dkES08W2xHuknwvs6CdPwI/2WBqG6l1NDTwOA==";
      };
    };
    "0.0.1790820109-g3273db" = {
      "darwin-arm64" = {
        package = "@ampcode/cli-darwin-arm64";
        integrity = "sha512-iRSlIWV5/xEAe8kB9v2UNUejj4PrtcjpAUtOwhNllufPcpX/UsBqVCaXc3qKrcNFI+srbKKqfvBnA92uBa4ZWA==";
      };
      "darwin-x64" = {
        package = "@ampcode/cli-darwin-x64";
        integrity = "sha512-CzJJcSk3oOuUig5okDMTuxOzvCVK37y8tIAMIEuwOp5p8QNoSAfuPN0M7pdOp2H7savyGcaUHFUYKNabCS2rGw==";
      };
      "linux-arm64" = {
        package = "@ampcode/cli-linux-arm64";
        integrity = "sha512-9Ux+jvlTNAI1AHyeE0IL4OBwOBjt72qsNzjDt9HHu89fpRIh5U56JdDsO7P7A/Qs4n4BEoNI9t63GQT6/vALPg==";
      };
      "linux-x64" = {
        package = "@ampcode/cli-linux-x64";
        integrity = "sha512-WBkiA2qLL9+vOtoYUkr1QssSsdQHfTkZbyAmiR0wJT/iWeTouEk/luejsAdFm+RQW3t7Vofx35dujyFxWZD9WA==";
      };
    };
  };

  # Cursor CLI (`cursor-agent`). Version strings are the full lab build ids used
  # in the download URL (downloads.cursor.com/lab/<version>/<os>/<arch>/). Older
  # builds have known-broken native-TUI approval handling (stuck render + dropped
  # answer keystroke); 2026.06.19 is the first that reliably completes the
  # on-screen "Run this command?" round-trip, so it is the default. Cursor has no
  # public release feed (vendor CDN / install script), so the discovery half
  # tracks the latest lab build from cursor.com/install rather than a Releases API.
  cursor-default = "2026.09.28-64d2043";
  cursor = [
    "2026.09.10-fd3934a"
    "2026.09.28-64d2043"
  ];

  # Per-version, per-platform sha256 (hex) of Cursor's `agent-cli-package.tar.gz`.
  # Platform keys match `agentPlatformKey` (node platform-arch); the builder maps
  # the dash to the slash the download layout uses (linux-x64 -> linux/x64).
  cursor-sha256 = {
    "2026.09.10-fd3934a" = {
      "linux-x64" = "27997c8391ad853a5a732b1845db8ef82a8ba6afb0f7829cc739464f8966e96e";
      "linux-arm64" = "e0494438b01c37bc34848491d1f3478ef469494c56caf020de11796d146db64a";
      "darwin-x64" = "964cc72e88125c6b48ecaaebef68bf7cb752eb7b9d010a5535cf9f8e677dcf83";
      "darwin-arm64" = "aec0b01ae056de48a02fe315fbf0580eb91377752d993307499988cbe0285423";
    };
    "2026.09.28-64d2043" = {
      "linux-x64" = "6e4cd936a4866b8a77c50ff51a564460d715772fabc477a01aa0f0455d9559f0";
      "linux-arm64" = "c737599b27d3d8d6743c72b487204e335f3a8ea2fdbaf18302ee207a646ffd8d";
      "darwin-x64" = "3efe0dff2f3d92a1e8139e33fef182801556b57ed50a6afd7bac19c4fad09549";
      "darwin-arm64" = "c0d7e9cd2e62438610b886d3439907dc1f98c2923b07b3a41416cc919aaf53c7";
    };
  };

  # AntiGravity CLI (`agy`) is distributed as a single native binary in GitHub
  # release archives. Keep this pin independent of the workstation profile so
  # review sessions, CI, containers, and VM starting points execute the same
  # tested release on every supported Unix platform.
  agy-default = "1.2.3";
  agy = [
    "1.1.10"
    "1.2.3"
  ];

  # Per-version, per-platform sha256 (hex) of `agy_cli_<platform>.tar.gz` from
  # https://github.com/google-antigravity/antigravity-cli/releases.
  agy-sha256 = {
    "1.1.10" = {
      "linux-x64" = "9e94cfffa869ee2bf9ab32e05eff3baa4661b66d5e00a2fd40a8c5dc6f9bd450";
      "linux-arm64" = "4308f85b1dd4f6b5654ea5f7a0962a482f33acf8169b2e6ac4aecdb209d13411";
      "darwin-x64" = "416ed1883c74072015cc8e5ec2768ac6ee4d2cd9e2f4ef68125e943e79794b5d";
      "darwin-arm64" = "0617d4aa7b0ea7ba1e24143b5178d28febaed8e5fd49b7e6e99765d4200d29ef";
    };
    "1.2.3" = {
      "linux-x64" = "57afb34f2a4be9296beb477e600761b6ac7401eb3a54a64a0014d573b7fc3af4";
      "linux-arm64" = "e500d8b5d61bf8420cd397a1dabfa80899817b850b57982a1f5d4742be2b5d05";
      "darwin-x64" = "5384ba8533bc40899526e4ee1d0ac6289e18503ccd28ca49ca5765fd3efea15e";
      "darwin-arm64" = "c244ec966f5d8c22d845117332a6858f3abaf0fb5c8058e337d51b77b2c93e50";
    };
  };

  # Grok CLI (xAI, `grok`). Vendor CDN (x.ai/cli) — no public release feed AND no
  # per-version publish dates, so the rolling 60-day window cannot be computed by
  # date. xAI PURGES old MINORS (every 0.1.x / 0.0.x build 404s) while the
  # CURRENT minor keeps a dense sequential patch run (0.2.0 .. 0.2.<latest>). We
  # therefore model grok's window as a FORWARD-CAPTURE slice: track the newest
  # few patches of the current minor (discovery reads x.ai/cli/stable and probes
  # grok-<minor>.<N> upward to find the newest); CI adds new patches and the set
  # self-resets when the minor rolls over. See scripts/agent_versions_common.py
  # (GROK_* helpers) and the Static-Binary-Command-Interception /
  # Agent-Test-Matrix-Completion follow-ups. Version strings are the plain
  # X.Y.Z build ids used in the download URL grok-<ver>-<os>-<arch>.
  # MiniMax Code (`mcode`, npm `@minimax-ai/code`; MiniMax Code campaign M21).
  # Not self-contained: it installs its npm dependencies and rebuilds the native
  # `better-sqlite3` addon, so each version needs a lock file
  # (nix/npm/minimax-code/<version>/package-lock.json, from `npm install
  # --package-lock-only --ignore-scripts` on that version's tarball), the
  # tarball's hash and the hash of its fetched dependencies. The default is the
  # version the integration was measured with (spec § Measured behaviour).
  minimax-code-default = "0.7.6";
  minimax-code = [
    "0.7.6"
    "0.7.7"
    "0.7.8"
    "0.7.9"
  ];
  minimax-code-npm = {
    "0.7.6" = {
      sourceHash = "sha256-m49LtpsDSAMSb792A5dyGwjSrwJFtyfn/R7TKtipiqU=";
      npmDepsHash = "sha256-f+f7hDWlT6L0sOcZTkVKCiU+3xmMLRtBr+5yCzLEjME=";
    };
    "0.7.7" = {
      sourceHash = "sha256-DyP/mLU7tBAKFRMxsEjIG/i6SEnv3iMk6SWUXo9A9sA=";
      npmDepsHash = "sha256-UjMGFk5TLt/46CEl7HydRYDRZQKmIdsIL8N/bMK0490=";
    };
    "0.7.8" = {
      sourceHash = "sha256-9JfwK6wPj8itN5HVnognIIaEq0Zr7JTNdwJZTRn1c1o=";
      npmDepsHash = "sha256-ipyoucE00+KELMiVWceCsJ3/iSADG65yYaEUoVUt894=";
    };
    "0.7.9" = {
      sourceHash = "sha256-r031nVvGPXFyLOemJ1g7CNsm0dZsUzMKdXayWsjE81g=";
      npmDepsHash = "sha256-w+Gm1P4rSUYHV9rFs0z5zUyhQfT57fbwvwqnS3KVYYw=";
    };
  };

  grok-default = "1.0.46";
  grok = [
    "1.0.44"
    "1.0.45"
    "1.0.46"
  ];

  # Per-version, per-platform sha256 (hex) of grok's bare CDN binary. Keys are
  # xAI's own <os>-<arch> download tokens (macos/linux × x86_64/aarch64), which
  # the builder uses verbatim in the URL — no dash->slash remap (unlike cursor).
  # Windows is intentionally omitted: the nix matrix never builds it.
  grok-sha256 = {
    "1.0.44" = {
      "linux-x86_64" = "f76431873efc5c8a50892d1e1247eaee23f6664bca385fbd55a06a8e7d3caedc";
      "linux-aarch64" = "a31506d73b4454bbf70c3c2821e41a042fa7838058ba1b271b009a926d175239";
      "macos-x86_64" = "b3346485ff2c00601d72300421769ad73323d92760f6f798c799f0aa4db33928";
      "macos-aarch64" = "b637a934c22ee480cc133a783712f5abd845ae87f7b0aa646c220af3d67f7c28";
    };
    "1.0.45" = {
      "linux-x86_64" = "3ef9bf5689ae9cc58f1bc918ae6067627a3667c7519245b9e8aacd9288559718";
      "linux-aarch64" = "c3b73519d6d3d5dfc6b8d22268f43f9095dd9fec9e368762c21d276dd478c15b";
      "macos-x86_64" = "95c5d8bb4f0c4a2b2e691290d324c55a94b8090dda9ed2588df4d016cceb0b2c";
      "macos-aarch64" = "7c850a97f900fee60b4cbe6b4aa2d873a0ceec9d11430e3a7917728e8c6091e1";
    };
    "1.0.46" = {
      "linux-x86_64" = "41626a53292324140b92556b9d42ff5542e3dcd04aff85eafb8689dd4adb44fc";
      "linux-aarch64" = "45b0943e736f00a249b9cf02af2be9e0749d97c09a6f55cfcf3029a1a836f23e";
      "macos-x86_64" = "5bfc1251b1a7307b9366d0cb5a1fd3f2563b5b319df49f9a9b09b4efe557fea8";
      "macos-aarch64" = "e8daa302364c9c3b6a5546d511cfbd1ab5e5d407a9b04282f660665ea405f9f3";
    };
  };
}
