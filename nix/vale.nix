# SPDX-License-Identifier: MPL-2.0
{
  pkgs,
  vale-std,
  vale-modelese,
  vale-global-english,
  vale-a11y,
}:

let
  styles = pkgs.runCommand "macrodoc-vale-styles" { } ''
    mkdir -p "$out/config/vocabularies"
    ln -s "${pkgs.valeStyles.google}/share/vale/styles/Google" "$out/Google"
    ln -s "${vale-std}/Std" "$out/Std"
    ln -s "${vale-modelese}/Modelese" "$out/Modelese"
    ln -s "${vale-global-english}/GlobalEnglish/styles/GlobalEnglish" "$out/GlobalEnglish"
    ln -s "${vale-global-english}/GlobalEnglish/styles/Controlled" "$out/Controlled"
    ln -s "${vale-global-english}/GlobalEnglish/styles/Strict" "$out/Strict"
    ln -s "${vale-a11y}/A11y/styles/A11y" "$out/A11y"
    ln -s "${vale-a11y}/A11y/styles/Inclusive" "$out/Inclusive"
    ln -s "${../.vale/styles/Macrodoc}" "$out/Macrodoc"
    ln -s "${../.vale/vocabularies/Macrodoc}" "$out/config/vocabularies/Macrodoc"
  '';

  config = pkgs.writeText "macrodoc-vale.ini" ''
    StylesPath = ${styles}
    ${builtins.readFile ../.vale.ini}
  '';
in
{
  inherit styles config;
}
